use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::trace::{TraceEvent, TraceEventCodes};
use rusqlite::{params, Connection, StatementStatus};

use super::device_config::{ManagedDeviceConnection, ManagedRegistration};
use super::schema;
use super::topology::{
    normalize_asset_name, normalize_observed_port_label, snapshot_incident_links_sql, AssetUpdate,
    LayoutPosition, LayoutUpdate, LinkEndpoint, LinkUpdate, NewAsset, NewLink, NewPort, PortUpdate,
    TopologyError, TopologyQueryControl, ASSET_PAGE_SELECT, DEVICE_LINK_GUARD_SELECT,
    MAX_LAYOUT_ASSETS, MAX_MANUAL_ASSETS_PER_WORKSPACE, MAX_MANUAL_LINKS_PER_WORKSPACE,
    MAX_MANUAL_PORTS_PER_ASSET, WORKSPACE_ASSET_COUNT_SELECT, WORKSPACE_OVERVIEW_DEVICE_BATCH,
};
use super::workspaces::{Workspace, WorkspaceError};
use super::{ManagedRouterBinding, TombstoneOutcome, TrafficDb};
use crate::secrets::{device_password_slot, EncryptedSecret, SecretCipher};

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

fn register_named(
    db: &TrafficDb,
    device_id: &str,
    workspace_id: Option<&str>,
    display_name: Option<&str>,
) -> ManagedRegistration {
    db.register_managed_device(
        device_id,
        workspace_id,
        display_name,
        &connection("192.0.2.1"),
        &secret(),
        10,
    )
    .unwrap()
}

fn register(db: &TrafficDb, device_id: &str, workspace_id: Option<&str>) -> ManagedRegistration {
    register_named(db, device_id, workspace_id, None)
}

fn default_workspace_id(db: &TrafficDb) -> String {
    db.default_workspace()
        .unwrap()
        .expect("fresh databases have a default workspace")
        .workspace_id
}

fn create_workspace(db: &TrafficDb, name: &str) -> Workspace {
    db.create_workspace(name, None, 20).unwrap()
}

fn binding(registration: &ManagedRegistration) -> ManagedRouterBinding {
    ManagedRouterBinding {
        router_id: registration.router_id,
        runtime_generation: registration.runtime_generation,
    }
}

fn raw_count(db: &TrafficDb, table: &str) -> i64 {
    db.test_connection()
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

fn new_asset<'a>(kind: &'a str, name: &'a str) -> NewAsset<'a> {
    NewAsset {
        kind,
        name,
        description: None,
        vendor: None,
        model: None,
        serial: None,
        management_address: None,
    }
}

fn v9_fixture() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    schema::create_v9_fixture(&conn).unwrap();
    conn
}

fn insert_managed_v9_router(
    conn: &Connection,
    id: i64,
    device_id: &str,
    workspace: &str,
    display_name: Option<&str>,
    fallback_target: &str,
) {
    conn.execute(
        "INSERT INTO routers(id, internal_uuid, fallback_target, identity_source,
             first_seen_at_ms, last_seen_at_ms, management_state, display_name)
         VALUES(?1, ?2, ?3, 'fallback', 1, 2, 'managed', ?4)",
        params![id, device_id, fallback_target, display_name],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO workspace_devices(router_id, workspace_id, added_at_ms)
         SELECT ?1, id, 1 FROM workspaces WHERE name = ?2",
        params![id, workspace],
    )
    .unwrap();
}

fn insert_interface(conn: &Connection, id: i64, router_id: i64, key: &str, name: &str) {
    conn.execute(
        "INSERT INTO router_interfaces(id, router_id, interface_key, name, kind,
             first_seen_at_ms, last_seen_at_ms)
         VALUES(?1, ?2, ?3, ?4, 'wan', 1, 2)",
        params![id, router_id, key, name],
    )
    .unwrap();
}

fn internal_workspace_id(conn: &Connection, public_id: &str) -> i64 {
    conn.query_row(
        "SELECT id FROM workspaces WHERE workspace_id = ?1",
        [public_id],
        |row| row.get(0),
    )
    .unwrap()
}

/// Seeds managed routers, memberships and their managed assets directly so the
/// overview can be exercised above the 500-device manual/read budgets without
/// paying per-device registration cost.
fn seed_managed_devices(db: &TrafficDb, workspace: &str, count: usize) {
    let conn = db.test_connection();
    let workspace_internal = internal_workspace_id(&conn, workspace);
    conn.execute_batch("BEGIN").unwrap();
    {
        let mut router = conn
            .prepare(
                "INSERT INTO routers(internal_uuid, fallback_target, identity_source,
                     first_seen_at_ms, last_seen_at_ms, management_state)
                 VALUES(?1, ?2, 'fallback', 1, 2, 'managed')",
            )
            .unwrap();
        let mut membership = conn
            .prepare(
                "INSERT INTO workspace_devices(router_id, workspace_id, added_at_ms)
                 VALUES(?1, ?2, 1)",
            )
            .unwrap();
        let mut asset = conn
            .prepare(
                "INSERT INTO network_assets(asset_id, router_id, workspace_id, kind, name,
                     revision, created_at_ms, updated_at_ms)
                 VALUES(?1, ?2, NULL, 'router', ?3, 0, 1, 1)",
            )
            .unwrap();
        for index in 0..count {
            router
                .execute(params![
                    format!("device/batch-{index:05}"),
                    format!("192.0.2.{}", index % 250 + 1)
                ])
                .unwrap();
            let router_id = conn.last_insert_rowid();
            membership
                .execute(params![router_id, workspace_internal])
                .unwrap();
            asset
                .execute(params![
                    format!("asset-batch-{index:05}"),
                    router_id,
                    format!("Device {index}")
                ])
                .unwrap();
        }
    }
    conn.execute_batch("COMMIT").unwrap();
}

/// Seeds unmanaged assets directly because the admission API caps a workspace
/// at 500; fixtures need unrelated inventory far beyond that budget.
fn seed_unmanaged_assets(conn: &Connection, workspace_internal: i64, count: usize, prefix: &str) {
    conn.execute_batch("BEGIN").unwrap();
    {
        let mut statement = conn
            .prepare(
                "INSERT INTO network_assets(asset_id, router_id, workspace_id, kind, name,
                     revision, created_at_ms, updated_at_ms)
                 VALUES(?1, NULL, ?2, 'switch', ?3, 0, 1, 1)",
            )
            .unwrap();
        for index in 0..count {
            statement
                .execute(params![
                    format!("{prefix}-{index:05}"),
                    workspace_internal,
                    format!("asset {prefix} {index}")
                ])
                .unwrap();
        }
    }
    conn.execute_batch("COMMIT").unwrap();
}

/// Seeds managed routers, their memberships and their router assets directly.
/// Registration would be far too slow for unrelated inventories of 20k rows.
fn seed_managed_assets(
    conn: &Connection,
    workspace_internal: i64,
    first_router_id: i64,
    count: usize,
    prefix: &str,
) {
    conn.execute_batch("BEGIN").unwrap();
    {
        let mut router = conn
            .prepare(
                "INSERT INTO routers(id, internal_uuid, fallback_target, identity_source,
                     first_seen_at_ms, last_seen_at_ms, management_state, runtime_generation)
                 VALUES(?1, ?2, ?3, 'fallback', 1, 1, 'managed', 0)",
            )
            .unwrap();
        let mut membership = conn
            .prepare(
                "INSERT INTO workspace_devices(router_id, workspace_id, added_at_ms)
                 VALUES(?1, ?2, 1)",
            )
            .unwrap();
        let mut asset = conn
            .prepare(
                "INSERT INTO network_assets(asset_id, router_id, workspace_id, kind, name,
                     revision, created_at_ms, updated_at_ms)
                 VALUES(?1, ?2, NULL, 'router', ?3, 0, 1, 1)",
            )
            .unwrap();
        for index in 0..count {
            let router_id = first_router_id + index as i64;
            let identity = format!("{prefix}-{index:05}");
            router
                .execute(params![router_id, format!("uuid-{identity}"), identity])
                .unwrap();
            membership
                .execute(params![router_id, workspace_internal])
                .unwrap();
            asset
                .execute(params![
                    format!("asset-{identity}"),
                    router_id,
                    format!("managed {prefix} {index}")
                ])
                .unwrap();
        }
    }
    conn.execute_batch("COMMIT").unwrap();
}

/// Seeds manual links directly; the scan guard must ignore them without
/// walking the global link table.
fn seed_links(
    conn: &Connection,
    workspace_internal: i64,
    source_asset: i64,
    target_asset: i64,
    count: usize,
    prefix: &str,
) {
    conn.execute_batch("BEGIN").unwrap();
    {
        let mut statement = conn
            .prepare(
                "INSERT INTO topology_links(link_id, workspace_id, source_asset_id,
                     target_asset_id, relation, layer, provenance, revision,
                     created_at_ms, updated_at_ms)
                 VALUES(?1, ?2, ?3, ?4, 'physical', 'physical', 'manual', 0, 1, 1)",
            )
            .unwrap();
        for index in 0..count {
            statement
                .execute(params![
                    format!("{prefix}-{index:05}"),
                    workspace_internal,
                    source_asset,
                    target_asset
                ])
                .unwrap();
        }
    }
    conn.execute_batch("COMMIT").unwrap();
}

fn query_plan(conn: &Connection, sql: &str, param_count: usize) -> String {
    let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    statement
        .query_map(
            rusqlite::params_from_iter(std::iter::repeat_n(Option::<i64>::None, param_count)),
            |row| row.get::<_, String>(3),
        )
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
        .join(" | ")
}

#[derive(Debug, Clone)]
struct StatementTrace {
    sql: String,
    vm_steps: i32,
    fullscan_steps: i32,
}

thread_local! {
    static STATEMENT_TRACES: RefCell<Vec<StatementTrace>> = const { RefCell::new(Vec::new()) };
}

fn record_statement(event: TraceEvent<'_>) {
    if let TraceEvent::Profile(statement, _) = event {
        STATEMENT_TRACES.with_borrow_mut(|traces| {
            traces.push(StatementTrace {
                sql: statement.sql().into_owned(),
                vm_steps: statement.get_status(StatementStatus::VmStep),
                fullscan_steps: statement.get_status(StatementStatus::FullscanStep),
            });
        });
    }
}

/// Runs `operation` with per-statement profiling enabled on the database
/// connection and returns the operation result plus the executed statements.
/// Statement status is read after each statement finishes, so `vm_steps` and
/// `fullscan_steps` are final.
fn capture_statements<T>(
    db: &TrafficDb,
    operation: impl FnOnce() -> T,
) -> (T, Vec<StatementTrace>) {
    {
        let mut conn = db.test_connection();
        STATEMENT_TRACES.with_borrow_mut(|traces| traces.clear());
        conn.trace_v2(
            TraceEventCodes::SQLITE_TRACE_PROFILE,
            Some(record_statement),
        )
        .unwrap();
    }
    let value = operation();
    let traces = {
        let mut conn = db.test_connection();
        conn.trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
            .unwrap();
        STATEMENT_TRACES.with_borrow_mut(std::mem::take)
    };
    (value, traces)
}

fn captured<'a>(traces: &'a [StatementTrace], sql: &str) -> &'a StatementTrace {
    traces
        .iter()
        .find(|trace| trace.sql == sql)
        .unwrap_or_else(|| {
            panic!(
                "statement was not executed: {}",
                traces
                    .iter()
                    .map(|trace| trace.sql.as_str())
                    .collect::<Vec<_>>()
                    .join(" | ")
            )
        })
}

fn total_vm_steps(traces: &[StatementTrace]) -> i32 {
    traces.iter().map(|trace| trace.vm_steps).sum()
}

#[test]
fn fresh_database_initializes_schema_v10_and_default_layout() {
    let db = test_db();
    let conn = db.test_connection();
    assert_eq!(schema::user_version(&conn).unwrap(), 10);
    for table in [
        "network_assets",
        "asset_ports",
        "topology_links",
        "topology_layouts",
        "topology_layout_nodes",
    ] {
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            1,
            "{table}"
        );
    }
    assert!(conn
        .prepare("SELECT 1 FROM pragma_table_info('router_interfaces') WHERE name='retired_at_ms'")
        .unwrap()
        .exists([])
        .unwrap());
    drop(conn);
    assert_eq!(raw_count(&db, "network_assets"), 0);
    assert_eq!(raw_count(&db, "asset_ports"), 0);
    assert_eq!(raw_count(&db, "topology_links"), 0);
    assert_eq!(raw_count(&db, "topology_layouts"), 1);
    let conn = db.test_connection();
    assert_eq!(
        conn.query_row(
            "SELECT view_key, revision FROM topology_layouts",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .unwrap(),
        ("default".into(), 0)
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
fn v9_upgrade_without_devices_creates_no_assets_or_ports() {
    let mut conn = v9_fixture();
    schema::apply_migrations(&mut conn, 9, None).unwrap();
    assert_eq!(schema::user_version(&conn).unwrap(), 10);
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM network_assets", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM asset_ports", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM topology_layout_nodes", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM topology_layouts", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        1
    );
}

#[test]
fn v9_upgrade_with_zero_workspaces_creates_no_default_layout() {
    let mut conn = v9_fixture();
    conn.execute("DELETE FROM workspaces", []).unwrap();
    schema::apply_migrations(&mut conn, 9, None).unwrap();
    assert_eq!(schema::user_version(&conn).unwrap(), 10);
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM workspaces", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM topology_layouts", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        0
    );
}

#[test]
fn v9_upgrade_backfills_multiple_workspaces_assets_ports_and_layouts() {
    let mut conn = v9_fixture();
    conn.execute(
        "INSERT INTO workspaces(workspace_id, name, description, revision, created_at_ms,
             updated_at_ms) VALUES('lab-workspace', 'Lab', NULL, 0, 1, 1)",
        [],
    )
    .unwrap();
    insert_managed_v9_router(&conn, 10, "device/A", "Default", Some("Edge"), "  core  ");
    insert_managed_v9_router(&conn, 11, "device/B", "Lab", None, "  branch  ");
    conn.execute_batch(
        "INSERT INTO routers(id, internal_uuid, fallback_target, identity_source,
             first_seen_at_ms, last_seen_at_ms, management_state)
         VALUES(12, 'device/history', '192.0.2.12', 'fallback', 1, 1, 'history_only');
         INSERT INTO routers(id, internal_uuid, fallback_target, identity_source,
             first_seen_at_ms, last_seen_at_ms, management_state, deleted_at_ms)
         VALUES(13, 'device/deleted', '192.0.2.13', 'fallback', 1, 1, 'deleted', 5);",
    )
    .unwrap();
    insert_interface(&conn, 100, 10, "routeros:*1", "ether1");
    insert_interface(&conn, 101, 10, "__aggregate__", "Aggregate");
    insert_interface(&conn, 102, 10, "routeros:*2", "   ");
    insert_interface(&conn, 110, 11, "routeros:*1", "  ether2  ");
    insert_interface(&conn, 120, 12, "routeros:*1", "history-port");

    schema::apply_migrations(&mut conn, 9, None).unwrap();
    assert_eq!(schema::user_version(&conn).unwrap(), 10);

    let assets: Vec<(i64, String, String, String, String)> = conn
        .prepare(
            "SELECT r.id, r.internal_uuid, a.kind, a.name, w.name
             FROM network_assets a
             JOIN routers r ON r.id = a.router_id
             JOIN workspace_devices wd ON wd.router_id = r.id
             JOIN workspaces w ON w.id = wd.workspace_id
             ORDER BY r.id",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        assets,
        vec![
            (
                10,
                "device/A".into(),
                "router".into(),
                "Edge".into(),
                "Default".into()
            ),
            (
                11,
                "device/B".into(),
                "router".into(),
                "branch".into(),
                "Lab".into()
            ),
        ]
    );
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM network_assets WHERE router_id IN (12, 13)",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        0
    );

    let ports: Vec<(i64, String, String)> = conn
        .prepare(
            "SELECT i.router_id, p.label, i.interface_key
             FROM asset_ports p JOIN router_interfaces i ON i.id = p.interface_id
             ORDER BY i.id",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        ports,
        vec![
            (10, "ether1".into(), "routeros:*1".into()),
            (10, "routeros:*2".into(), "routeros:*2".into()),
            (11, "ether2".into(), "routeros:*1".into()),
        ]
    );
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM topology_layouts WHERE view_key = 'default'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        2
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
fn v9_upgrade_normalizes_names_without_rewriting_router_fields() {
    let mut conn = v9_fixture();
    let overlong = "a".repeat(300);
    let multibyte = "𐐷".repeat(130);
    insert_managed_v9_router(
        &conn,
        10,
        "device/display",
        "Default",
        Some("Edge"),
        "ignored",
    );
    insert_managed_v9_router(
        &conn,
        11,
        "device/padded",
        "Default",
        None,
        "  core-router  ",
    );
    insert_managed_v9_router(
        &conn,
        12,
        "device/blank-display",
        "Default",
        Some("   "),
        "  padded  ",
    );
    insert_managed_v9_router(&conn, 13, "device/empty-target", "Default", None, "");
    insert_managed_v9_router(&conn, 14, "device/overlong", "Default", None, &overlong);
    insert_managed_v9_router(&conn, 15, "device/multibyte", "Default", None, &multibyte);
    insert_managed_v9_router(&conn, 16, "", "Default", None, "");
    insert_interface(&conn, 100, 10, "routeros:*1", "  ether1  ");
    insert_interface(&conn, 101, 10, "routeros:*9", "   ");
    insert_interface(&conn, 102, 10, "", "");
    insert_interface(&conn, 103, 10, "__aggregate__", "Aggregate");

    schema::apply_migrations(&mut conn, 9, None).unwrap();

    let names: Vec<(i64, String)> = conn
        .prepare("SELECT router_id, name FROM network_assets ORDER BY router_id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let names = names
        .into_iter()
        .collect::<std::collections::HashMap<_, _>>();
    assert_eq!(names[&10], "Edge");
    assert_eq!(names[&11], "core-router");
    assert_eq!(names[&12], "padded");
    assert_eq!(names[&13], "device-device/empty-target");
    assert_eq!(names[&14], "a".repeat(128));
    assert_eq!(names[&15], "𐐷".repeat(128));
    assert_eq!(names[&16], "device");
    for name in names.values() {
        assert_eq!(name.trim(), name);
        assert!((1..=128).contains(&name.chars().count()), "{name:?}");
    }

    let routers: Vec<(i64, String, Option<String>, String)> = conn
        .prepare(
            "SELECT id, internal_uuid, display_name, fallback_target
             FROM routers WHERE id BETWEEN 10 AND 16 ORDER BY id",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(routers[0].1, "device/display");
    assert_eq!(routers[0].2.as_deref(), Some("Edge"));
    assert_eq!(routers[1].1, "device/padded");
    assert_eq!(routers[1].2, None);
    assert_eq!(routers[1].3, "  core-router  ");
    assert_eq!(routers[3].3, "");
    assert_eq!(routers[5].3, multibyte);
    assert_eq!(routers[6].1, "");

    let ports: Vec<String> = conn
        .prepare("SELECT label FROM asset_ports ORDER BY interface_id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(ports, vec!["ether1", "routeros:*9", "port"]);
}

#[test]
fn normalization_trims_whitespace_exposed_by_truncation() {
    let asset_target = format!("{} tail", "x".repeat(127));
    let asset_name = normalize_asset_name(None, &asset_target, "device/boundary");
    assert_eq!(asset_name, "x".repeat(127));
    assert_eq!(asset_name.trim(), asset_name);
    assert_eq!(asset_name.chars().count(), 127);

    let unicode_target = format!("{} tail", "\u{10437}".repeat(127));
    let unicode_name = normalize_asset_name(None, &unicode_target, "device/unicode");
    assert_eq!(unicode_name, "\u{10437}".repeat(127));
    assert_eq!(unicode_name.chars().count(), 127);
    assert_eq!(unicode_name.trim(), unicode_name);

    let port_name = format!("{} tail", "p".repeat(127));
    let label = normalize_observed_port_label(&port_name, "routeros:*boundary");
    assert_eq!(label, "p".repeat(127));
    assert_eq!(label.trim(), label);
    assert_eq!(label.chars().count(), 127);

    let key_fallback = format!("{} tail", "k".repeat(127));
    let fallback_label = normalize_observed_port_label("   ", &key_fallback);
    assert_eq!(fallback_label, "k".repeat(127));
    assert_eq!(fallback_label.trim(), fallback_label);
}

#[test]
fn v9_upgrade_normalizes_truncation_boundary_whitespace_and_reopens_cleanly() {
    let database = TempDatabase::new("truncation");
    let asset_target = format!("{} tail", "x".repeat(127));
    let port_name = format!("{} tail", "p".repeat(127));
    {
        let mut conn = Connection::open(&database.0).unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        schema::create_v9_fixture(&conn).unwrap();
        insert_managed_v9_router(&conn, 10, "device/boundary", "Default", None, &asset_target);
        insert_interface(&conn, 100, 10, "routeros:*boundary", &port_name);
        schema::apply_migrations(&mut conn, 9, None).unwrap();
        assert_eq!(schema::user_version(&conn).unwrap(), 10);
    }

    let conn = Connection::open(&database.0).unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    assert_eq!(schema::user_version(&conn).unwrap(), 10);

    let (kind, name): (String, String) = conn
        .query_row(
            "SELECT kind, name FROM network_assets WHERE router_id = 10",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(kind, "router");
    assert_eq!(name, "x".repeat(127));
    assert_eq!(name.trim(), name);
    assert_eq!(name.chars().count(), 127);

    let (label, interface_key, interface_name): (String, String, String) = conn
        .query_row(
            "SELECT p.label, i.interface_key, i.name
             FROM asset_ports p
             JOIN router_interfaces i ON i.id = p.interface_id
             WHERE p.interface_id = 100",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(label, "p".repeat(127));
    assert_eq!(label.trim(), label);
    assert_eq!(label.chars().count(), 127);
    assert_eq!(interface_key, "routeros:*boundary");
    assert_eq!(interface_name, port_name);

    let (internal_uuid, display_name, fallback_target): (String, Option<String>, String) = conn
        .query_row(
            "SELECT internal_uuid, display_name, fallback_target
             FROM routers WHERE id = 10",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(internal_uuid, "device/boundary");
    assert_eq!(display_name, None);
    assert_eq!(fallback_target, asset_target);
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        0
    );
}

#[test]
fn v9_upgrade_preserves_inventory_beyond_admission_budgets() {
    let mut conn = v9_fixture();
    let workspace: i64 = conn
        .query_row(
            "SELECT id FROM workspaces WHERE name = 'Default'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    {
        let tx = conn.transaction().unwrap();
        for index in 0..501 {
            let id = 1_000 + index;
            tx.execute(
                "INSERT INTO routers(id, internal_uuid, fallback_target, identity_source,
                     first_seen_at_ms, last_seen_at_ms, management_state)
                 VALUES(?1, ?2, '192.0.2.1', 'fallback', 1, 1, 'managed')",
                params![id, format!("device/{index}")],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO workspace_devices(router_id, workspace_id, added_at_ms)
                 VALUES(?1, ?2, 1)",
                params![id, workspace],
            )
            .unwrap();
        }
        for index in 0..257 {
            tx.execute(
                "INSERT INTO router_interfaces(id, router_id, interface_key, name, kind,
                     first_seen_at_ms, last_seen_at_ms)
                 VALUES(?1, 1000, ?2, ?3, 'wan', 1, 1)",
                params![
                    10_000 + index,
                    format!("routeros:{index}"),
                    format!("ether{index}")
                ],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    }
    schema::apply_migrations(&mut conn, 9, None).unwrap();
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM network_assets", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        501
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM asset_ports", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        257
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
fn v10_migration_failure_rolls_back_schema_and_backfill() {
    let mut conn = v9_fixture();
    let asset_target = format!("{} tail", "x".repeat(127));
    let port_name = format!("{} tail", "p".repeat(127));
    insert_managed_v9_router(&conn, 10, "device/A", "Default", None, &asset_target);
    insert_interface(&conn, 100, 10, "routeros:*boundary", &port_name);
    conn.execute_batch(
        "CREATE TRIGGER fail_v10_record BEFORE INSERT ON database_migrations
         WHEN NEW.version = 10
         BEGIN SELECT RAISE(ABORT, 'forced v10 record failure'); END;",
    )
    .unwrap();
    let error = schema::apply_migrations(&mut conn, 9, None).unwrap_err();
    assert!(error.to_string().contains("forced v10 record failure"));
    assert_eq!(schema::user_version(&conn).unwrap(), 9);
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table'
             AND name IN ('network_assets','asset_ports','topology_links',
                          'topology_layouts','topology_layout_nodes')",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        0
    );
    assert!(!conn
        .prepare("SELECT 1 FROM pragma_table_info('router_interfaces') WHERE name='retired_at_ms'")
        .unwrap()
        .exists([])
        .unwrap());
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM routers", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM router_interfaces", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    let (internal_uuid, display_name, fallback_target): (String, Option<String>, String) = conn
        .query_row(
            "SELECT internal_uuid, display_name, fallback_target
             FROM routers WHERE id = 10",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(internal_uuid, "device/A");
    assert_eq!(display_name, None);
    assert_eq!(fallback_target, asset_target);
    let (interface_key, interface_name): (String, String) = conn
        .query_row(
            "SELECT interface_key, name FROM router_interfaces WHERE id = 100",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(interface_key, "routeros:*boundary");
    assert_eq!(interface_name, port_name);
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM database_migrations WHERE version = 10",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        0
    );
}

#[test]
fn v10_backfill_constraint_failure_rolls_back_schema_and_source_rows() {
    let mut conn = v9_fixture();
    let asset_target = format!("{} tail", "x".repeat(127));
    let port_name = format!("{} tail", "p".repeat(127));
    conn.execute(
        "INSERT INTO routers(id, internal_uuid, fallback_target, identity_source,
             first_seen_at_ms, last_seen_at_ms, management_state)
         VALUES(10, 'device/unmembered', ?1, 'fallback', 1, 2, 'managed')",
        params![asset_target],
    )
    .unwrap();
    insert_interface(&conn, 100, 10, "routeros:*boundary", &port_name);

    // The asset trigger rejects the missing v9 membership during backfill.
    let error = schema::apply_migrations(&mut conn, 9, None).unwrap_err();
    assert!(error
        .to_string()
        .contains("managed asset requires workspace membership"));
    assert_eq!(schema::user_version(&conn).unwrap(), 9);
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table'
             AND name IN ('network_assets','asset_ports','topology_links',
                          'topology_layouts','topology_layout_nodes')",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        0
    );
    assert!(!conn
        .prepare("SELECT 1 FROM pragma_table_info('router_interfaces') WHERE name='retired_at_ms'")
        .unwrap()
        .exists([])
        .unwrap());
    let (internal_uuid, display_name, fallback_target): (String, Option<String>, String) = conn
        .query_row(
            "SELECT internal_uuid, display_name, fallback_target
             FROM routers WHERE id = 10",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(internal_uuid, "device/unmembered");
    assert_eq!(display_name, None);
    assert_eq!(fallback_target, asset_target);
    let (interface_key, interface_name): (String, String) = conn
        .query_row(
            "SELECT interface_key, name FROM router_interfaces WHERE id = 100",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(interface_key, "routeros:*boundary");
    assert_eq!(interface_name, port_name);
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM database_migrations WHERE version = 10",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        0
    );
}

#[test]
fn registration_creates_one_managed_asset_and_preserves_legacy_ids() {
    let db = test_db();
    let lab = create_workspace(&db, "Lab");
    let registration = register_named(
        &db,
        "legacy:device/001",
        Some(&lab.workspace_id),
        Some("Edge Router"),
    );
    assert_eq!(registration.device_id, "legacy:device/001");
    let row = db
        .find_managed_device("legacy:device/001")
        .unwrap()
        .unwrap();
    assert_eq!(
        row.asset_id.as_deref(),
        Some(registration.asset_id.as_str())
    );
    assert_eq!(row.workspace_id.as_deref(), Some(lab.workspace_id.as_str()));
    let asset = db
        .get_asset(&lab.workspace_id, &registration.asset_id)
        .unwrap();
    assert!(asset.managed);
    assert_eq!(asset.kind, "router");
    assert_eq!(asset.name, "Edge Router");
    assert_eq!(asset.device_id.as_deref(), Some("legacy:device/001"));
    assert_eq!(asset.workspace_id, lab.workspace_id);
    assert_eq!(raw_count(&db, "network_assets"), 1);
    assert_eq!(raw_count(&db, "asset_ports"), 0);
    assert_eq!(db.workspace_asset_count(&lab.workspace_id).unwrap(), 1);

    // The asset identity survives a membership move; the public device id and
    // the router row are untouched.
    let other = create_workspace(&db, "Other");
    db.move_device(&other.workspace_id, "legacy:device/001", 30)
        .unwrap();
    let moved = db
        .find_managed_device("legacy:device/001")
        .unwrap()
        .unwrap();
    assert_eq!(moved.device_id, "legacy:device/001");
    assert_eq!(
        moved.asset_id.as_deref(),
        Some(registration.asset_id.as_str())
    );
    assert_eq!(
        moved.workspace_id.as_deref(),
        Some(other.workspace_id.as_str())
    );
    assert_eq!(
        db.get_asset(&other.workspace_id, &registration.asset_id)
            .unwrap()
            .workspace_id,
        other.workspace_id
    );
}

struct TempDatabase(std::path::PathBuf);

impl TempDatabase {
    fn new(name: &str) -> Self {
        Self(std::env::temp_dir().join(format!(
            "routerview-rv020-{name}-{}.db",
            uuid::Uuid::new_v4()
        )))
    }
}

impl Drop for TempDatabase {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.0.display()));
        }
    }
}

#[test]
fn topology_state_survives_a_connection_reopen() {
    let database = TempDatabase::new("reopen");
    let (workspace_id, asset_id, device_id) = {
        let db = TrafficDb::open(&database.0).unwrap();
        let cipher = SecretCipher::from_bytes([91; 32]);
        let instance_id = db.instance_id().unwrap();
        let slot = device_password_slot("device/A");
        let secret = cipher.encrypt(&instance_id, &slot, b"password").unwrap();
        let workspace = create_workspace(&db, "Lab");
        let device = db
            .register_managed_device(
                "device/A",
                Some(&workspace.workspace_id),
                None,
                &connection("192.0.2.1"),
                &secret,
                10,
            )
            .unwrap();
        let other = db
            .create_unmanaged_asset(&workspace.workspace_id, new_asset("switch", "Switch"), 30)
            .unwrap();
        let endpoint = LinkEndpoint {
            asset_id: device.asset_id.clone(),
            port_id: None,
        };
        let target = LinkEndpoint {
            asset_id: other.asset_id.clone(),
            port_id: None,
        };
        db.create_manual_link(
            &workspace.workspace_id,
            NewLink {
                source: &endpoint,
                target: &target,
                relation: "physical",
                layer: None,
                label: None,
                notes: None,
            },
            30,
        )
        .unwrap();
        db.put_layout(
            &workspace.workspace_id,
            "default",
            LayoutUpdate {
                expected_revision: 0,
                viewport_x: 2.0,
                viewport_y: 3.0,
                viewport_zoom: 1.25,
                positions: vec![LayoutPosition {
                    asset_id: device.asset_id.clone(),
                    x: 4.0,
                    y: 5.0,
                }],
            },
            30,
        )
        .unwrap();
        (
            workspace.workspace_id,
            device.asset_id,
            "device/A".to_string(),
        )
    };

    let db = TrafficDb::open(&database.0).unwrap();
    assert_eq!(
        db.workspace_for_device(&device_id)
            .unwrap()
            .unwrap()
            .workspace_id,
        workspace_id
    );
    assert_eq!(db.assets_in_workspace(&workspace_id).unwrap(), 2);
    assert_eq!(db.list_links(&workspace_id, 10, None).unwrap().total, 1);
    let layout = db.get_layout(&workspace_id, "default").unwrap();
    assert_eq!(layout.revision, 1);
    assert_eq!(layout.viewport_zoom, 1.25);
    assert_eq!(layout.stored_count, 1);
    assert_eq!(layout.positions[0].asset_id, asset_id);
    let conn = db.test_connection();
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        0
    );
}

#[test]
fn registration_rolls_back_every_row_when_asset_creation_fails() {
    let db = test_db();
    db.test_connection()
        .execute_batch(
            "CREATE TRIGGER fail_managed_asset BEFORE INSERT ON network_assets
             BEGIN SELECT RAISE(ABORT, 'forced asset failure'); END;",
        )
        .unwrap();
    let error = db
        .register_managed_device(
            "device/A",
            None,
            None,
            &connection("192.0.2.1"),
            &secret(),
            10,
        )
        .unwrap_err();
    assert!(matches!(error, WorkspaceError::Database(_)));
    assert_eq!(raw_count(&db, "routers"), 0);
    assert_eq!(raw_count(&db, "managed_device_config"), 0);
    assert_eq!(raw_count(&db, "encrypted_secrets"), 0);
    assert_eq!(raw_count(&db, "workspace_devices"), 0);
    assert_eq!(raw_count(&db, "network_assets"), 0);
}

#[test]
fn duplicate_managed_assets_and_invalid_ownership_are_rejected_at_sql_boundary() {
    let db = test_db();
    let registration = register(&db, "device/A", None);
    let default = default_workspace_id(&db);
    let conn = db.test_connection();

    let duplicate = conn.execute(
        "INSERT INTO network_assets(asset_id, router_id, kind, name, revision,
             created_at_ms, updated_at_ms)
         VALUES('duplicate-asset', ?1, 'router', 'Duplicate', 0, 1, 1)",
        [registration.router_id],
    );
    assert!(duplicate.is_err(), "router_id must be unique");

    for (router_id, workspace_id, kind) in [
        (Option::<i64>::None, Option::<i64>::None, "switch"),
        (Some(registration.router_id), Some(1), "router"),
        (Some(registration.router_id), None, "switch"),
    ] {
        let result = conn.execute(
            "INSERT INTO network_assets(asset_id, router_id, workspace_id, kind, name,
                 revision, created_at_ms, updated_at_ms)
             VALUES(?1, ?2, ?3, ?4, 'Invalid', 0, 1, 1)",
            params![
                format!("invalid-{router_id:?}-{workspace_id:?}-{kind}"),
                router_id,
                workspace_id,
                kind
            ],
        );
        assert!(result.is_err(), "{router_id:?} {workspace_id:?} {kind}");
    }

    let asset_internal: i64 = conn
        .query_row(
            "SELECT id FROM network_assets WHERE router_id = ?1",
            [registration.router_id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(conn
        .execute(
            "UPDATE network_assets SET router_id = NULL, workspace_id = 1 WHERE id = ?1",
            [asset_internal],
        )
        .is_err());
    assert!(conn
        .execute(
            "UPDATE network_assets SET workspace_id = 1 WHERE id = ?1",
            [asset_internal],
        )
        .is_err());
    assert!(conn
        .execute("DELETE FROM network_assets WHERE id = ?1", [asset_internal])
        .is_err());
    assert!(conn
        .execute(
            "DELETE FROM workspace_devices WHERE router_id = ?1",
            [registration.router_id],
        )
        .is_err());
    assert!(conn
        .execute(
            "INSERT INTO network_assets(asset_id, workspace_id, kind, name, revision,
                 created_at_ms, updated_at_ms)
             VALUES('invalid-workspace-asset', 999, 'switch', 'Invalid', 0, 1, 1)",
            [],
        )
        .is_err());

    // A managed router without membership cannot receive an asset.
    conn.execute(
        "INSERT INTO routers(id, internal_uuid, fallback_target, identity_source,
             first_seen_at_ms, last_seen_at_ms, management_state)
         VALUES(900, 'device/unbound', '192.0.2.9', 'fallback', 1, 1, 'managed')",
        [],
    )
    .unwrap();
    assert!(conn
        .execute(
            "INSERT INTO network_assets(asset_id, router_id, kind, name, revision,
                 created_at_ms, updated_at_ms)
             VALUES('unbound-asset', 900, 'router', 'Unbound', 0, 1, 1)",
            [],
        )
        .is_err());

    // The unmanaged asset check is backed by the workspaces foreign key.
    assert!(conn
        .execute(
            "INSERT INTO network_assets(asset_id, workspace_id, kind, name, revision,
                 created_at_ms, updated_at_ms)
             SELECT 'fk-asset', id, 'switch', 'FK', 0, 1, 1
             FROM workspaces WHERE workspace_id = ?1",
            [default],
        )
        .is_ok());

    // An observed port may only reference an interface of its own asset.
    conn.execute(
        "INSERT INTO router_interfaces(id, router_id, interface_key, name, kind,
             first_seen_at_ms, last_seen_at_ms)
         VALUES(500, ?1, 'routeros:*1', 'ether1', 'wan', 1, 1)",
        [registration.router_id],
    )
    .unwrap();
    assert!(conn
        .execute(
            "INSERT INTO asset_ports(port_id, asset_id, interface_id, label, medium,
                 revision, created_at_ms, updated_at_ms)
             SELECT 'wrong-owner-port', id, 500, 'ether1', 'unknown', 0, 1, 1
             FROM network_assets WHERE asset_id = 'fk-asset'",
            [],
        )
        .is_err());
    conn.execute(
        "INSERT INTO asset_ports(port_id, asset_id, interface_id, label, medium,
             revision, created_at_ms, updated_at_ms)
         SELECT 'right-owner-port', id, 500, 'ether1', 'unknown', 0, 1, 1
         FROM network_assets WHERE router_id = ?1",
        [registration.router_id],
    )
    .unwrap();
    assert!(conn
        .execute(
            "UPDATE asset_ports SET asset_id = (
                 SELECT id FROM network_assets WHERE asset_id = 'fk-asset')
             WHERE port_id = 'right-owner-port'",
            [],
        )
        .is_err());
}

#[test]
fn manual_assets_enforce_types_names_cas_and_managed_immutability() {
    let db = test_db();
    let workspace = default_workspace_id(&db);
    assert!(matches!(
        db.create_unmanaged_asset(&workspace, new_asset("bridge", "Bad"), 30)
            .unwrap_err(),
        TopologyError::Invalid(_)
    ));
    assert!(matches!(
        db.create_unmanaged_asset(&workspace, new_asset("switch", "   "), 30)
            .unwrap_err(),
        TopologyError::Invalid(_)
    ));

    let asset = db
        .create_unmanaged_asset(&workspace, new_asset("switch", "  Core  "), 30)
        .unwrap();
    assert_eq!(asset.name, "Core");
    assert!(!asset.managed);
    assert_eq!(asset.revision, 0);
    assert_eq!(asset.workspace_id, workspace);

    let updated = db
        .update_asset(
            &workspace,
            &asset.asset_id,
            AssetUpdate {
                vendor: Some(Some("Ubiquiti")),
                model: Some(Some("USW-24")),
                description: Some(Some("lab switch")),
                ..AssetUpdate::default()
            },
            0,
            40,
        )
        .unwrap();
    assert_eq!(updated.vendor.as_deref(), Some("Ubiquiti"));
    assert_eq!(updated.description.as_deref(), Some("lab switch"));
    assert_eq!(updated.revision, 1);
    assert!(matches!(
        db.update_asset(&workspace, &asset.asset_id, AssetUpdate::default(), 0, 50,)
            .unwrap_err(),
        TopologyError::RevisionConflict
    ));
    let cleared = db
        .update_asset(
            &workspace,
            &asset.asset_id,
            AssetUpdate {
                vendor: Some(None),
                ..AssetUpdate::default()
            },
            1,
            50,
        )
        .unwrap();
    assert_eq!(cleared.vendor, None);
    assert_eq!(cleared.model.as_deref(), Some("USW-24"));
    assert!(matches!(
        db.update_asset(
            &workspace,
            &asset.asset_id,
            AssetUpdate {
                kind: Some("bridge"),
                ..AssetUpdate::default()
            },
            2,
            50,
        )
        .unwrap_err(),
        TopologyError::Invalid(_)
    ));

    let page = db.list_assets(&workspace, 10, None).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.assets[0].asset_id, asset.asset_id);
    let registration = register(&db, "device/managed", None);
    assert_eq!(db.list_assets(&workspace, 10, None).unwrap().total, 2);
    assert!(matches!(
        db.delete_asset(&workspace, &registration.asset_id, 0)
            .unwrap_err(),
        TopologyError::ManagedAssetImmutable
    ));
    assert!(matches!(
        db.delete_asset(&workspace, &asset.asset_id, 0).unwrap_err(),
        TopologyError::RevisionConflict
    ));
    db.delete_asset(&workspace, &asset.asset_id, 2).unwrap();
    assert_eq!(db.assets_in_workspace(&workspace).unwrap(), 1);
    assert!(matches!(
        db.get_asset(&workspace, &asset.asset_id).unwrap_err(),
        TopologyError::AssetNotFound(_)
    ));
}

#[test]
fn workspace_creation_and_deletion_manage_layout_and_asset_scope() {
    let db = test_db();
    let workspace = create_workspace(&db, "Lab");
    let layout = db.get_layout(&workspace.workspace_id, "default").unwrap();
    assert_eq!(layout.workspace_id, workspace.workspace_id);
    assert_eq!(layout.revision, 0);
    assert_eq!(layout.asset_count, 0);
    assert!(layout.complete);

    let asset = db
        .create_unmanaged_asset(&workspace.workspace_id, new_asset("switch", "Core"), 30)
        .unwrap();
    let summaries = db.list_workspace_summaries().unwrap();
    let summary = summaries
        .iter()
        .find(|summary| summary.workspace.workspace_id == workspace.workspace_id)
        .unwrap();
    assert_eq!(summary.asset_count, 1);
    assert_eq!(summary.device_count, 0);
    assert!(matches!(
        db.delete_workspace(&workspace.workspace_id, workspace.revision)
            .unwrap_err(),
        WorkspaceError::NotEmpty {
            devices: 0,
            assets: 1
        }
    ));
    assert!(db.get_layout(&workspace.workspace_id, "default").is_ok());

    db.delete_asset(&workspace.workspace_id, &asset.asset_id, 0)
        .unwrap();
    db.delete_workspace(&workspace.workspace_id, workspace.revision)
        .unwrap();
    assert!(matches!(
        db.get_layout(&workspace.workspace_id, "default")
            .unwrap_err(),
        TopologyError::WorkspaceNotFound(_)
    ));
}

#[test]
fn manual_asset_admission_limit_is_enforced_inside_the_insert_transaction() {
    let db = test_db();
    let workspace = default_workspace_id(&db);
    for index in 0..MAX_MANUAL_ASSETS_PER_WORKSPACE {
        db.create_unmanaged_asset(&workspace, new_asset("host", &format!("host {index}")), 30)
            .unwrap();
    }
    assert!(matches!(
        db.create_unmanaged_asset(&workspace, new_asset("host", "overflow"), 30)
            .unwrap_err(),
        TopologyError::AssetLimitReached { .. }
    ));
    assert_eq!(db.assets_in_workspace(&workspace).unwrap(), 500);
}

#[test]
fn manual_ports_enforce_asset_ownership_cas_and_admission() {
    let db = test_db();
    let workspace = default_workspace_id(&db);
    let asset = db
        .create_unmanaged_asset(&workspace, new_asset("switch", "Switch"), 30)
        .unwrap();
    let other = db
        .create_unmanaged_asset(&workspace, new_asset("switch", "Other"), 30)
        .unwrap();
    assert!(matches!(
        db.create_manual_port(
            &workspace,
            &asset.asset_id,
            NewPort {
                label: "P1",
                medium: Some("coax"),
                notes: None,
            },
            30,
        )
        .unwrap_err(),
        TopologyError::Invalid(_)
    ));
    let port = db
        .create_manual_port(
            &workspace,
            &asset.asset_id,
            NewPort {
                label: "  P1  ",
                medium: Some("copper"),
                notes: Some("uplink"),
            },
            30,
        )
        .unwrap();
    assert!(!port.observed);
    assert!(port.active);
    assert_eq!(port.label, "P1");
    assert_eq!(port.medium, "copper");
    assert_eq!(port.asset_id, asset.asset_id);

    let updated = db
        .update_port(
            &workspace,
            &asset.asset_id,
            &port.port_id,
            PortUpdate {
                label: Some("P2"),
                medium: None,
                notes: Some(None),
            },
            0,
            40,
        )
        .unwrap();
    assert_eq!(updated.label, "P2");
    assert_eq!(updated.medium, "copper");
    assert_eq!(updated.notes, None);
    assert_eq!(updated.revision, 1);
    assert!(matches!(
        db.update_port(
            &workspace,
            &asset.asset_id,
            &port.port_id,
            PortUpdate::default(),
            0,
            50,
        )
        .unwrap_err(),
        TopologyError::RevisionConflict
    ));
    assert!(matches!(
        db.update_port(
            &workspace,
            &other.asset_id,
            &port.port_id,
            PortUpdate::default(),
            1,
            50,
        )
        .unwrap_err(),
        TopologyError::PortNotFound(_)
    ));
    let page = db
        .list_ports(&workspace, &asset.asset_id, 10, None)
        .unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.ports[0].port_id, port.port_id);
    db.delete_port(&workspace, &asset.asset_id, &port.port_id, 1)
        .unwrap();
    assert_eq!(
        db.list_ports(&workspace, &asset.asset_id, 10, None)
            .unwrap()
            .total,
        0
    );

    for index in 0..MAX_MANUAL_PORTS_PER_ASSET {
        db.create_manual_port(
            &workspace,
            &asset.asset_id,
            NewPort {
                label: &format!("port {index}"),
                medium: None,
                notes: None,
            },
            30,
        )
        .unwrap();
    }
    assert!(matches!(
        db.create_manual_port(
            &workspace,
            &asset.asset_id,
            NewPort {
                label: "overflow",
                medium: None,
                notes: None,
            },
            30,
        )
        .unwrap_err(),
        TopologyError::PortLimitReached { .. }
    ));
}

#[test]
fn observed_port_projection_follows_interface_identity_and_retirement() {
    let db = test_db();
    let registration = register(&db, "device/A", None);
    let binding = binding(&registration);
    let interface = db
        .upsert_router_interface(binding, "routeros:*1", "ether1", "wan", None, 100)
        .unwrap();
    assert!(db
        .project_observed_port(binding, interface.id, "  ether1  ", "routeros:*1", 100)
        .unwrap());
    let asset = db
        .get_asset(&default_workspace_id(&db), &registration.asset_id)
        .unwrap();
    let ports = db
        .list_ports(&asset.workspace_id, &asset.asset_id, 10, None)
        .unwrap();
    assert_eq!(ports.total, 1);
    let port = &ports.ports[0];
    assert!(port.observed);
    assert!(port.active);
    assert_eq!(port.label, "ether1");
    assert_eq!(port.interface_key.as_deref(), Some("routeros:*1"));

    // Renames follow the interface; the port identity and revision stay stable.
    db.upsert_router_interface(binding, "routeros:*1", "wan-uplink", "wan", None, 200)
        .unwrap();
    db.project_observed_port(binding, interface.id, "  wan-uplink ", "routeros:*1", 200)
        .unwrap();
    let renamed = db
        .list_ports(&asset.workspace_id, &asset.asset_id, 10, None)
        .unwrap();
    assert_eq!(renamed.ports[0].port_id, port.port_id);
    assert_eq!(renamed.ports[0].label, "wan-uplink");
    assert_eq!(renamed.ports[0].revision, 0);
    assert!(matches!(
        db.update_port(
            &asset.workspace_id,
            &asset.asset_id,
            &port.port_id,
            PortUpdate::default(),
            0,
            200,
        )
        .unwrap_err(),
        TopologyError::ObservedPortImmutable
    ));
    assert!(matches!(
        db.delete_port(&asset.workspace_id, &asset.asset_id, &port.port_id, 0)
            .unwrap_err(),
        TopologyError::ObservedPortImmutable
    ));

    // An absent interface is retired without deleting the row; reappearance
    // clears retirement.
    db.retire_absent_interfaces(binding, &[], 300).unwrap();
    let retired = db
        .list_ports(&asset.workspace_id, &asset.asset_id, 10, None)
        .unwrap();
    assert!(!retired.ports[0].active);
    assert_eq!(retired.ports[0].port_id, port.port_id);
    db.retire_absent_interfaces(binding, &["routeros:*1".into()], 400)
        .unwrap();
    let active = db
        .list_ports(&asset.workspace_id, &asset.asset_id, 10, None)
        .unwrap();
    assert!(active.ports[0].active);

    // The aggregate interface is never a port.
    let aggregate = db
        .upsert_router_interface(
            binding,
            "__aggregate__",
            "Aggregate",
            "aggregate",
            None,
            500,
        )
        .unwrap();
    assert!(!db
        .project_observed_port(binding, aggregate.id, "Aggregate", "__aggregate__", 500)
        .unwrap());
    assert_eq!(
        db.list_ports(&asset.workspace_id, &asset.asset_id, 10, None)
            .unwrap()
            .total,
        1
    );

    // A managed router without an asset is a projection no-op.
    let bare = db.create_test_router(None, "192.0.2.2", 1_000).unwrap();
    let bare_binding = ManagedRouterBinding {
        router_id: bare.id,
        runtime_generation: 0,
    };
    let bare_interface = db
        .upsert_router_interface(bare_binding, "routeros:*1", "ether1", "wan", None, 1_000)
        .unwrap();
    assert!(!db
        .project_observed_port(
            bare_binding,
            bare_interface.id,
            "ether1",
            "routeros:*1",
            1_000,
        )
        .unwrap());
}

#[test]
fn observed_port_projection_normalizes_truncation_boundary_whitespace() {
    let db = test_db();
    let registration = register(&db, "device/boundary", None);
    let binding = binding(&registration);
    let interface_key = "routeros:*boundary";
    let interface_name = format!("{} tail", "p".repeat(127));
    let interface = db
        .upsert_router_interface(binding, interface_key, &interface_name, "wan", None, 100)
        .unwrap();
    assert!(db
        .project_observed_port(binding, interface.id, &interface_name, interface_key, 100)
        .unwrap());

    let asset = db
        .get_asset(&default_workspace_id(&db), &registration.asset_id)
        .unwrap();
    let ports = db
        .list_ports(&asset.workspace_id, &asset.asset_id, 10, None)
        .unwrap();
    assert_eq!(ports.total, 1);
    assert_eq!(ports.ports[0].label, "p".repeat(127));
    assert_eq!(ports.ports[0].label.trim(), ports.ports[0].label);
    assert_eq!(ports.ports[0].interface_key.as_deref(), Some(interface_key));

    let conn = db.test_connection();
    let (label, stored_name): (String, String) = conn
        .query_row(
            "SELECT p.label, i.name
             FROM asset_ports p
             JOIN router_interfaces i ON i.id = p.interface_id
             WHERE p.interface_id = ?1",
            [interface.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(label, "p".repeat(127));
    assert_eq!(stored_name, interface_name);
    drop(conn);

    // Retirement and reappearance keep the same normalized label.
    db.retire_absent_interfaces(binding, &[], 200).unwrap();
    let retired = db
        .list_ports(&asset.workspace_id, &asset.asset_id, 10, None)
        .unwrap();
    assert!(!retired.ports[0].active);
    assert_eq!(retired.ports[0].label, "p".repeat(127));
    db.retire_absent_interfaces(binding, &[interface_key.into()], 300)
        .unwrap();
    let active = db
        .list_ports(&asset.workspace_id, &asset.asset_id, 10, None)
        .unwrap();
    assert!(active.ports[0].active);
    assert_eq!(active.ports[0].label, "p".repeat(127));
}

#[test]
fn links_validate_scope_ports_provenance_and_cascade_behavior() {
    let db = test_db();
    let default = default_workspace_id(&db);
    let other = create_workspace(&db, "Other");
    let a = db
        .create_unmanaged_asset(&default, new_asset("switch", "A"), 30)
        .unwrap();
    let b = db
        .create_unmanaged_asset(&default, new_asset("switch", "B"), 30)
        .unwrap();
    let remote = db
        .create_unmanaged_asset(&other.workspace_id, new_asset("switch", "Remote"), 30)
        .unwrap();
    let port_a = db
        .create_manual_port(
            &default,
            &a.asset_id,
            NewPort {
                label: "a1",
                medium: Some("copper"),
                notes: None,
            },
            30,
        )
        .unwrap();
    let port_b = db
        .create_manual_port(
            &default,
            &b.asset_id,
            NewPort {
                label: "b1",
                medium: Some("copper"),
                notes: None,
            },
            30,
        )
        .unwrap();

    let endpoint = |asset: &str, port: Option<&str>| LinkEndpoint {
        asset_id: asset.to_string(),
        port_id: port.map(str::to_string),
    };
    let link = db
        .create_manual_link(
            &default,
            NewLink {
                source: &endpoint(&a.asset_id, Some(&port_a.port_id)),
                target: &endpoint(&b.asset_id, Some(&port_b.port_id)),
                relation: "physical",
                layer: Some("physical"),
                label: Some("uplink"),
                notes: None,
            },
            30,
        )
        .unwrap();
    assert_eq!(link.provenance, "manual");
    assert_eq!(
        link.source.port_id.as_deref(),
        Some(port_a.port_id.as_str())
    );
    assert_eq!(
        link.target.port_id.as_deref(),
        Some(port_b.port_id.as_str())
    );
    assert!(matches!(
        db.create_manual_link(
            &default,
            NewLink {
                source: &endpoint(&a.asset_id, None),
                target: &endpoint(&a.asset_id, None),
                relation: "physical",
                layer: None,
                label: None,
                notes: None,
            },
            30,
        )
        .unwrap_err(),
        TopologyError::Invalid(_)
    ));
    assert!(matches!(
        db.create_manual_link(
            &default,
            NewLink {
                source: &endpoint(&a.asset_id, None),
                target: &endpoint(&remote.asset_id, None),
                relation: "physical",
                layer: None,
                label: None,
                notes: None,
            },
            30,
        )
        .unwrap_err(),
        TopologyError::AssetNotFound(_)
    ));
    assert!(matches!(
        db.create_manual_link(
            &default,
            NewLink {
                source: &endpoint(&a.asset_id, Some(&port_b.port_id)),
                target: &endpoint(&b.asset_id, None),
                relation: "physical",
                layer: None,
                label: None,
                notes: None,
            },
            30,
        )
        .unwrap_err(),
        TopologyError::Invalid(_)
    ));

    let second = db
        .create_manual_link(
            &default,
            NewLink {
                source: &endpoint(&a.asset_id, None),
                target: &endpoint(&b.asset_id, None),
                relation: "wireless",
                layer: Some("logical"),
                label: None,
                notes: Some("backup"),
            },
            30,
        )
        .unwrap();
    assert_eq!(db.list_links(&default, 10, None).unwrap().total, 2);

    let updated = db
        .update_manual_link(
            &default,
            &link.link_id,
            LinkUpdate {
                source: Some(&endpoint(&a.asset_id, None)),
                target: Some(&endpoint(&b.asset_id, None)),
                relation: Some("logical"),
                layer: Some("logical"),
                label: Some(None),
                notes: Some(Some("moved")),
            },
            0,
            40,
        )
        .unwrap();
    assert_eq!(updated.relation, "logical");
    assert_eq!(updated.layer, "logical");
    assert_eq!(updated.label, None);
    assert_eq!(updated.notes.as_deref(), Some("moved"));
    assert_eq!(updated.revision, 1);
    assert!(matches!(
        db.update_manual_link(
            &default,
            &link.link_id,
            LinkUpdate {
                source: Some(&endpoint(&a.asset_id, None)),
                target: Some(&endpoint(&b.asset_id, None)),
                relation: Some("physical"),
                layer: Some("physical"),
                label: None,
                notes: None,
            },
            0,
            50,
        )
        .unwrap_err(),
        TopologyError::RevisionConflict
    ));

    // Raw writes are stopped by the CHECK and trigger backstops.
    let conn = db.test_connection();
    let internal = |asset_id: &str| -> i64 {
        conn.query_row(
            "SELECT id FROM network_assets WHERE asset_id = ?1",
            [asset_id],
            |row| row.get(0),
        )
        .unwrap()
    };
    let (a_internal, b_internal, remote_internal) = (
        internal(&a.asset_id),
        internal(&b.asset_id),
        internal(&remote.asset_id),
    );
    let port_b_internal: i64 = conn
        .query_row(
            "SELECT id FROM asset_ports WHERE port_id = ?1",
            [port_b.port_id.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(conn
        .execute(
            "INSERT INTO topology_links(link_id, workspace_id, source_asset_id,
                 target_asset_id, source_port_id, relation, layer, provenance, revision,
                 created_at_ms, updated_at_ms)
             SELECT 'wrong-port-link', id, ?1, ?2, ?3, 'physical', 'physical', 'manual', 0, 1, 1
             FROM workspaces WHERE workspace_id = ?4",
            params![a_internal, b_internal, port_b_internal, default],
        )
        .is_err());
    assert!(conn
        .execute(
            "INSERT INTO topology_links(link_id, workspace_id, source_asset_id,
                 target_asset_id, relation, layer, provenance, revision,
                 created_at_ms, updated_at_ms)
             SELECT 'self-link', id, ?1, ?1, 'physical', 'physical', 'manual', 0, 1, 1
             FROM workspaces WHERE workspace_id = ?2",
            params![a_internal, default],
        )
        .is_err());
    assert!(conn
        .execute(
            "INSERT INTO topology_links(link_id, workspace_id, source_asset_id,
                 target_asset_id, relation, layer, provenance, revision,
                 created_at_ms, updated_at_ms)
             SELECT 'cross-link', id, ?1, ?2, 'physical', 'physical', 'manual', 0, 1, 1
             FROM workspaces WHERE workspace_id = ?3",
            params![a_internal, remote_internal, default],
        )
        .is_err());
    assert!(conn
        .execute(
            "INSERT INTO topology_links(link_id, workspace_id, source_asset_id,
                 target_asset_id, relation, layer, provenance, confidence, revision,
                 created_at_ms, updated_at_ms)
             SELECT 'manual-confidence', id, ?1, ?2, 'physical', 'physical', 'manual', 0.5, 0, 1, 1
             FROM workspaces WHERE workspace_id = ?3",
            params![a_internal, b_internal, default],
        )
        .is_err());
    assert!(conn
        .execute(
            "INSERT INTO topology_links(link_id, workspace_id, source_asset_id,
                 target_asset_id, relation, layer, provenance, revision,
                 created_at_ms, updated_at_ms)
             SELECT 'observed-missing-time', id, ?1, ?2, 'physical', 'physical', 'observed', 0, 1, 1
             FROM workspaces WHERE workspace_id = ?3",
            params![a_internal, b_internal, default],
        )
        .is_err());
    conn.execute(
        "INSERT INTO topology_links(link_id, workspace_id, source_asset_id,
             target_asset_id, relation, layer, provenance, first_seen_at_ms,
             last_seen_at_ms, revision, created_at_ms, updated_at_ms)
         SELECT 'observed-link', id, ?1, ?2, 'physical', 'physical', 'observed', 1, 2, 0, 1, 1
         FROM workspaces WHERE workspace_id = ?3",
        params![a_internal, b_internal, default],
    )
    .unwrap();
    drop(conn);
    assert!(matches!(
        db.update_manual_link(
            &default,
            "observed-link",
            LinkUpdate {
                source: Some(&endpoint(&a.asset_id, None)),
                target: Some(&endpoint(&b.asset_id, None)),
                relation: Some("physical"),
                layer: Some("physical"),
                label: None,
                notes: None,
            },
            0,
            60,
        )
        .unwrap_err(),
        TopologyError::LinkNotManual
    ));
    db.delete_link(&default, "observed-link", 0).unwrap();

    // Deleting a port that a link still references must null only that
    // endpoint. This is the ON DELETE SET NULL path, not a pre-cleared link.
    let port_link = db
        .create_manual_link(
            &default,
            NewLink {
                source: &endpoint(&a.asset_id, Some(&port_a.port_id)),
                target: &endpoint(&b.asset_id, Some(&port_b.port_id)),
                relation: "physical",
                layer: Some("physical"),
                label: Some("degrade"),
                notes: Some("kept"),
            },
            30,
        )
        .unwrap();
    db.delete_port(&default, &a.asset_id, &port_a.port_id, 0)
        .unwrap();
    let links = db.list_links(&default, 10, None).unwrap();
    assert_eq!(links.total, 3);
    let degraded = links
        .links
        .iter()
        .find(|candidate| candidate.link_id == port_link.link_id)
        .unwrap();
    assert_eq!(degraded.source.asset_id, a.asset_id);
    assert_eq!(degraded.target.asset_id, b.asset_id);
    assert_eq!(degraded.source.port_id, None);
    assert_eq!(
        degraded.target.port_id.as_deref(),
        Some(port_b.port_id.as_str())
    );
    assert_eq!(degraded.label.as_deref(), Some("degrade"));
    assert_eq!(degraded.notes.as_deref(), Some("kept"));
    assert_eq!(degraded.revision, 0);
    let untouched = links
        .links
        .iter()
        .find(|candidate| candidate.link_id == second.link_id)
        .unwrap();
    assert_eq!(untouched.source.asset_id, a.asset_id);
    assert_eq!(untouched.target.asset_id, b.asset_id);
    assert_eq!(untouched.source.port_id, None);
    assert_eq!(untouched.target.port_id, None);

    // Deleting an asset cascades its incident links.
    db.delete_asset(&default, &b.asset_id, 0).unwrap();
    assert_eq!(db.list_links(&default, 10, None).unwrap().total, 0);
}

#[test]
fn manual_link_admission_limit_is_enforced() {
    let db = test_db();
    let default = default_workspace_id(&db);
    let a = db
        .create_unmanaged_asset(&default, new_asset("switch", "A"), 30)
        .unwrap();
    let b = db
        .create_unmanaged_asset(&default, new_asset("switch", "B"), 30)
        .unwrap();
    {
        let conn = db.test_connection();
        let workspace: i64 = conn
            .query_row(
                "SELECT id FROM workspaces WHERE workspace_id = ?1",
                [default.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        let (a_internal, b_internal): (i64, i64) = conn
            .query_row(
                "SELECT
                     (SELECT id FROM network_assets WHERE asset_id = ?1),
                     (SELECT id FROM network_assets WHERE asset_id = ?2)",
                params![a.asset_id, b.asset_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        for index in 0..MAX_MANUAL_LINKS_PER_WORKSPACE {
            tx.execute(
                "INSERT INTO topology_links(link_id, workspace_id, source_asset_id,
                     target_asset_id, relation, layer, provenance, revision,
                     created_at_ms, updated_at_ms)
                 VALUES(?1, ?2, ?3, ?4, 'physical', 'physical', 'manual', 0, 1, 1)",
                params![
                    format!("bulk-link-{index}"),
                    workspace,
                    a_internal,
                    b_internal
                ],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    }
    let endpoint = LinkEndpoint {
        asset_id: a.asset_id.clone(),
        port_id: None,
    };
    let target = LinkEndpoint {
        asset_id: b.asset_id.clone(),
        port_id: None,
    };
    assert!(matches!(
        db.create_manual_link(
            &default,
            NewLink {
                source: &endpoint,
                target: &target,
                relation: "physical",
                layer: None,
                label: None,
                notes: None,
            },
            30,
        )
        .unwrap_err(),
        TopologyError::LinkLimitReached { .. }
    ));
}

#[test]
fn layout_replacement_scope_and_capacity_are_enforced() {
    let db = test_db();
    let default = default_workspace_id(&db);
    let other = create_workspace(&db, "Other");
    let a = register(&db, "device/A", None);
    let b = register(&db, "device/B", None);
    let manual = db
        .create_unmanaged_asset(&default, new_asset("server", "Server"), 30)
        .unwrap();
    let remote = db
        .create_unmanaged_asset(&other.workspace_id, new_asset("server", "Remote"), 30)
        .unwrap();

    let empty = db.get_layout(&default, "default").unwrap();
    assert_eq!(empty.revision, 0);
    assert_eq!(empty.asset_count, 3);
    assert_eq!(empty.stored_count, 0);
    assert!(!empty.complete);
    assert!(empty.positions.is_empty());

    let positions = vec![
        LayoutPosition {
            asset_id: a.asset_id.clone(),
            x: 10.0,
            y: 20.0,
        },
        LayoutPosition {
            asset_id: b.asset_id.clone(),
            x: 30.0,
            y: 40.0,
        },
        LayoutPosition {
            asset_id: manual.asset_id.clone(),
            x: 50.0,
            y: 60.0,
        },
    ];
    let layout = db
        .put_layout(
            &default,
            "default",
            LayoutUpdate {
                expected_revision: 0,
                viewport_x: 1.0,
                viewport_y: 2.0,
                viewport_zoom: 1.5,
                positions: positions.clone(),
            },
            40,
        )
        .unwrap();
    assert_eq!(layout.revision, 1);
    assert_eq!(layout.stored_count, 3);
    assert!(layout.complete);
    assert_eq!(layout.viewport_x, 1.0);
    assert_eq!(layout.viewport_y, 2.0);
    assert_eq!(layout.viewport_zoom, 1.5);
    let mut expected_positions = positions.clone();
    expected_positions.sort_by(|left, right| left.asset_id.cmp(&right.asset_id));
    assert_eq!(layout.positions, expected_positions);

    assert!(matches!(
        db.put_layout(
            &default,
            "default",
            LayoutUpdate {
                expected_revision: 0,
                viewport_x: 0.0,
                viewport_y: 0.0,
                viewport_zoom: 1.0,
                positions: positions.clone(),
            },
            50,
        )
        .unwrap_err(),
        TopologyError::RevisionConflict
    ));
    let duplicate = vec![positions[0].clone(), positions[0].clone()];
    assert!(matches!(
        db.put_layout(
            &default,
            "default",
            LayoutUpdate {
                expected_revision: 1,
                viewport_x: 0.0,
                viewport_y: 0.0,
                viewport_zoom: 1.0,
                positions: duplicate,
            },
            50,
        )
        .unwrap_err(),
        TopologyError::Invalid(_)
    ));
    for invalid in [
        LayoutPosition {
            asset_id: "unknown-asset".into(),
            x: 0.0,
            y: 0.0,
        },
        LayoutPosition {
            asset_id: remote.asset_id.clone(),
            x: 0.0,
            y: 0.0,
        },
        LayoutPosition {
            asset_id: a.asset_id.clone(),
            x: f64::NAN,
            y: 0.0,
        },
        LayoutPosition {
            asset_id: a.asset_id.clone(),
            x: 10_000_001.0,
            y: 0.0,
        },
    ] {
        assert!(matches!(
            db.put_layout(
                &default,
                "default",
                LayoutUpdate {
                    expected_revision: 1,
                    viewport_x: 0.0,
                    viewport_y: 0.0,
                    viewport_zoom: 1.0,
                    positions: vec![invalid],
                },
                50,
            )
            .unwrap_err(),
            TopologyError::Invalid(_)
        ));
    }
    assert!(matches!(
        db.put_layout(
            &default,
            "default",
            LayoutUpdate {
                expected_revision: 1,
                viewport_x: 0.0,
                viewport_y: 0.0,
                viewport_zoom: 9.0,
                positions: positions.clone(),
            },
            50,
        )
        .unwrap_err(),
        TopologyError::Invalid(_)
    ));

    // A full replacement omits unplaced assets.
    let replaced = db
        .put_layout(
            &default,
            "default",
            LayoutUpdate {
                expected_revision: 1,
                viewport_x: 0.0,
                viewport_y: 0.0,
                viewport_zoom: 1.0,
                positions: vec![positions[0].clone()],
            },
            60,
        )
        .unwrap();
    assert_eq!(replaced.revision, 2);
    assert_eq!(replaced.stored_count, 1);
    assert!(!replaced.complete);
    assert_eq!(replaced.positions, vec![positions[0].clone()]);

    // Raw scope backstops.
    let conn = db.test_connection();
    let (layout_internal, remote_internal): (i64, i64) = conn
        .query_row(
            "SELECT
                 (SELECT l.id FROM topology_layouts l JOIN workspaces w
                  ON w.id = l.workspace_id WHERE w.workspace_id = ?1 AND l.view_key='default'),
                 (SELECT id FROM network_assets WHERE asset_id = ?2)",
            params![default, remote.asset_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert!(conn
        .execute(
            "INSERT INTO topology_layout_nodes(layout_id, asset_id, x, y)
             VALUES(?1, ?2, 0, 0)",
            params![layout_internal, remote_internal],
        )
        .is_err());
    assert!(conn
        .execute(
            "UPDATE topology_layouts SET workspace_id = 999 WHERE id = ?1",
            [layout_internal],
        )
        .is_err());
    drop(conn);

    // Deleting an asset cascades its position.
    db.delete_asset(&default, &manual.asset_id, 0).unwrap();
    let after_delete = db.get_layout(&default, "default").unwrap();
    assert_eq!(after_delete.asset_count, 2);
    assert_eq!(after_delete.stored_count, 1);

    // Exceeding the layout asset budget refuses the whole write.
    {
        let conn = db.test_connection();
        let workspace: i64 = conn
            .query_row(
                "SELECT id FROM workspaces WHERE workspace_id = ?1",
                [default.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        for index in 0..(MAX_LAYOUT_ASSETS + 1) {
            tx.execute(
                "INSERT INTO network_assets(asset_id, workspace_id, kind, name, revision,
                     created_at_ms, updated_at_ms)
                 VALUES(?1, ?2, 'host', ?3, 0, 1, 1)",
                params![
                    format!("capacity-asset-{index}"),
                    workspace,
                    format!("capacity {index}")
                ],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    }
    assert!(matches!(
        db.put_layout(
            &default,
            "default",
            LayoutUpdate {
                expected_revision: 2,
                viewport_x: 0.0,
                viewport_y: 0.0,
                viewport_zoom: 1.0,
                positions: vec![positions[0].clone()],
            },
            70,
        )
        .unwrap_err(),
        TopologyError::LayoutCapacityExceeded { .. }
    ));
    let unchanged = db.get_layout(&default, "default").unwrap();
    assert_eq!(unchanged.revision, 2);
    assert_eq!(unchanged.positions, vec![positions[0].clone()]);
}

#[test]
fn move_rejects_linked_devices_and_cleans_source_layout_atomically() {
    let db = test_db();
    let default = default_workspace_id(&db);
    let lab = create_workspace(&db, "Lab");
    let a = register(&db, "device/A", None);
    let b = register(&db, "device/B", None);
    let a_asset = db.get_asset(&default, &a.asset_id).unwrap();
    let b_asset = db.get_asset(&default, &b.asset_id).unwrap();
    let manual = db
        .create_unmanaged_asset(&default, new_asset("switch", "Manual"), 30)
        .unwrap();
    assert_eq!(
        db.get_asset(&default, &a.asset_id).unwrap().workspace_id,
        default
    );

    let a_endpoint = LinkEndpoint {
        asset_id: a_asset.asset_id.clone(),
        port_id: None,
    };
    let b_endpoint = LinkEndpoint {
        asset_id: b_asset.asset_id.clone(),
        port_id: None,
    };
    let link = db
        .create_manual_link(
            &default,
            NewLink {
                source: &a_endpoint,
                target: &b_endpoint,
                relation: "physical",
                layer: None,
                label: None,
                notes: None,
            },
            30,
        )
        .unwrap();
    db.put_layout(
        &default,
        "default",
        LayoutUpdate {
            expected_revision: 0,
            viewport_x: 0.0,
            viewport_y: 0.0,
            viewport_zoom: 1.0,
            positions: vec![
                LayoutPosition {
                    asset_id: a_asset.asset_id.clone(),
                    x: 1.0,
                    y: 1.0,
                },
                LayoutPosition {
                    asset_id: b_asset.asset_id.clone(),
                    x: 2.0,
                    y: 2.0,
                },
                LayoutPosition {
                    asset_id: manual.asset_id.clone(),
                    x: 3.0,
                    y: 3.0,
                },
            ],
        },
        30,
    )
    .unwrap();

    let error = db
        .move_device(&lab.workspace_id, "device/A", 40)
        .unwrap_err();
    assert!(matches!(error, WorkspaceError::DeviceHasLinks));
    {
        let conn = db.test_connection();
        let target: i64 = conn
            .query_row(
                "SELECT id FROM workspaces WHERE workspace_id = ?1",
                [lab.workspace_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(conn
            .execute(
                "UPDATE workspace_devices SET workspace_id = ?1 WHERE router_id = ?2",
                params![target, a.router_id],
            )
            .is_err());
    }
    assert_eq!(
        db.workspace_for_device("device/A")
            .unwrap()
            .unwrap()
            .workspace_id,
        default
    );
    assert_eq!(db.list_links(&default, 10, None).unwrap().total, 1);
    let unchanged = db.get_layout(&default, "default").unwrap();
    assert_eq!(unchanged.stored_count, 3);

    db.delete_link(&default, &link.link_id, 0).unwrap();
    db.move_device(&lab.workspace_id, "device/A", 50).unwrap();
    assert_eq!(
        db.workspace_for_device("device/A")
            .unwrap()
            .unwrap()
            .workspace_id,
        lab.workspace_id
    );
    assert_eq!(
        db.get_asset(&lab.workspace_id, &a.asset_id)
            .unwrap()
            .workspace_id,
        lab.workspace_id
    );
    let source = db.get_layout(&default, "default").unwrap();
    assert_eq!(source.stored_count, 2);
    assert!(source
        .positions
        .iter()
        .any(|position| position.asset_id == b_asset.asset_id));
    assert!(source
        .positions
        .iter()
        .any(|position| position.asset_id == manual.asset_id));
    let target = db.get_layout(&lab.workspace_id, "default").unwrap();
    assert_eq!(target.asset_count, 1);
    assert_eq!(target.stored_count, 0);

    // Repeating the same move leaves stored target positions intact.
    db.put_layout(
        &lab.workspace_id,
        "default",
        LayoutUpdate {
            expected_revision: 0,
            viewport_x: 0.0,
            viewport_y: 0.0,
            viewport_zoom: 1.0,
            positions: vec![LayoutPosition {
                asset_id: a_asset.asset_id.clone(),
                x: 5.0,
                y: 5.0,
            }],
        },
        60,
    )
    .unwrap();
    db.move_device(&lab.workspace_id, "device/A", 70).unwrap();
    assert_eq!(
        db.get_layout(&lab.workspace_id, "default")
            .unwrap()
            .stored_count,
        1
    );
}

#[test]
fn tombstone_removes_graph_scope_and_preserves_history_and_unrelated_assets() {
    let db = test_db();
    let default = default_workspace_id(&db);
    let registration = register(&db, "device/A", None);
    let binding = binding(&registration);
    let interface = db
        .upsert_router_interface(binding, "routeros:*1", "ether1", "wan", None, 100)
        .unwrap();
    db.project_observed_port(binding, interface.id, "ether1", "routeros:*1", 100)
        .unwrap();
    db.test_connection()
        .execute(
            "INSERT INTO traffic_samples(router_id, interface_id, started_at_ms, ended_at_ms,
                 duration_ms, download_bytes, upload_bytes, download_bps, upload_bps,
                 quality, source, created_at_ms)
             VALUES(?1, ?2, 1, 2, 1, 10, 5, 80, 40, 'exact', 'fixture', 2)",
            params![registration.router_id, interface.id],
        )
        .unwrap();
    let manual = db
        .create_unmanaged_asset(&default, new_asset("switch", "Stay"), 30)
        .unwrap();
    let a_endpoint = LinkEndpoint {
        asset_id: registration.asset_id.clone(),
        port_id: None,
    };
    let manual_endpoint = LinkEndpoint {
        asset_id: manual.asset_id.clone(),
        port_id: None,
    };
    db.create_manual_link(
        &default,
        NewLink {
            source: &a_endpoint,
            target: &manual_endpoint,
            relation: "physical",
            layer: None,
            label: None,
            notes: None,
        },
        30,
    )
    .unwrap();
    db.put_layout(
        &default,
        "default",
        LayoutUpdate {
            expected_revision: 0,
            viewport_x: 0.0,
            viewport_y: 0.0,
            viewport_zoom: 1.0,
            positions: vec![
                LayoutPosition {
                    asset_id: registration.asset_id.clone(),
                    x: 1.0,
                    y: 1.0,
                },
                LayoutPosition {
                    asset_id: manual.asset_id.clone(),
                    x: 2.0,
                    y: 2.0,
                },
            ],
        },
        30,
    )
    .unwrap();

    assert!(matches!(
        db.tombstone_managed_device("device/A", 200).unwrap(),
        TombstoneOutcome::Tombstoned { .. }
    ));
    assert_eq!(raw_count(&db, "network_assets"), 1);
    assert_eq!(raw_count(&db, "asset_ports"), 0);
    assert_eq!(raw_count(&db, "topology_links"), 0);
    assert_eq!(raw_count(&db, "workspace_devices"), 0);
    let layout = db.get_layout(&default, "default").unwrap();
    assert_eq!(layout.stored_count, 1);
    assert_eq!(layout.positions[0].asset_id, manual.asset_id);

    let conn = db.test_connection();
    let preserved: (String, i64, i64) = conn
        .query_row(
            "SELECT r.management_state,
                    (SELECT COUNT(*) FROM traffic_samples WHERE router_id = r.id),
                    (SELECT COUNT(*) FROM router_interfaces WHERE router_id = r.id)
             FROM routers r WHERE r.id = ?1",
            [registration.router_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(preserved, ("deleted".into(), 1, 1));
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM managed_device_config WHERE router_id = ?1",
            [registration.router_id],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM encrypted_secrets WHERE name = ?1",
            [device_password_slot("device/A")],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        0
    );
    drop(conn);
    let row = db.find_managed_device("device/A").unwrap().unwrap();
    assert_eq!(row.management_state, "deleted");
    assert!(row.asset_id.is_none());
    assert!(row.workspace_id.is_none());

    // Repeating the tombstone is idempotent.
    assert!(matches!(
        db.tombstone_managed_device("device/A", 300).unwrap(),
        TombstoneOutcome::AlreadyDeleted { .. }
    ));
    assert_eq!(raw_count(&db, "network_assets"), 1);
}

#[test]
fn nul_code_points_are_removed_from_derived_labels() {
    assert_eq!(
        normalize_asset_name(Some("\0Edge"), "ignored", "device/a"),
        "Edge"
    );
    assert_eq!(
        normalize_asset_name(Some("Edge\0Switch"), "ignored", "device/a"),
        "EdgeSwitch"
    );
    assert_eq!(
        normalize_asset_name(Some("Edge\0"), "ignored", "device/a"),
        "Edge"
    );
    assert_eq!(
        normalize_asset_name(Some("\0"), "  core  ", "device/a"),
        "core"
    );
    assert_eq!(
        normalize_asset_name(Some("\0\0\0"), "ignored", "device/a"),
        "ignored"
    );
    assert_eq!(
        normalize_asset_name(Some("\0"), "\0", "device/a"),
        "device-device/a"
    );
    assert_eq!(normalize_asset_name(Some("\0\0"), "\0", "\0"), "device");
    assert_eq!(normalize_asset_name(Some("  \0  "), "  ", ""), "device");
    assert_eq!(normalize_asset_name(Some("\0路由器\0"), "", ""), "路由器");
    assert_eq!(
        normalize_asset_name(Some("Valid Ünicode"), "", ""),
        "Valid Ünicode"
    );

    let asset_boundary = format!("{}\0 tail", "x".repeat(127));
    assert_eq!(
        normalize_asset_name(Some(&asset_boundary), "", ""),
        "x".repeat(127)
    );
    let unicode = "\u{10437}".repeat(130);
    let unicode_name = normalize_asset_name(Some(&unicode), "", "");
    assert_eq!(unicode_name, "\u{10437}".repeat(128));
    assert_eq!(unicode_name.chars().count(), 128);

    assert_eq!(
        normalize_observed_port_label("\0ether1", "routeros:*1"),
        "ether1"
    );
    assert_eq!(
        normalize_observed_port_label("eth\0er2", "routeros:*2"),
        "ether2"
    );
    assert_eq!(
        normalize_observed_port_label("ether3\0", "routeros:*3"),
        "ether3"
    );
    assert_eq!(
        normalize_observed_port_label("\0", "routeros:*4"),
        "routeros:*4"
    );
    assert_eq!(normalize_observed_port_label("\0\0", "\0"), "port");
    assert_eq!(normalize_observed_port_label("\0  ", "\0 "), "port");
    assert_eq!(
        normalize_observed_port_label("", "\0routeros:*5"),
        "routeros:*5"
    );
    let port_boundary = format!("{}\0 tail", "p".repeat(127));
    assert_eq!(
        normalize_observed_port_label(&port_boundary, "routeros:*6"),
        "p".repeat(127)
    );
    let unicode_port =
        normalize_observed_port_label(&format!("\0{}", "路由器".repeat(50)), "routeros:*7");
    assert_eq!(unicode_port, "路由器".repeat(42) + "路由");
    assert_eq!(unicode_port.chars().count(), 128);
    for label in [
        normalize_observed_port_label("\0ether1", "routeros:*1"),
        normalize_observed_port_label(port_boundary.as_str(), "routeros:*6"),
    ] {
        assert!(!label.contains('\0'));
        assert_eq!(label.trim(), label);
        assert!((1..=128).contains(&label.chars().count()), "{label:?}");
    }
}

#[test]
fn v9_upgrade_removes_nul_code_points_and_reopens_cleanly() {
    let database = TempDatabase::new("nul-upgrade");
    let boundary_port = format!("{}\0 tail", "x".repeat(127));
    let boundary_label = "x".repeat(127);
    let routers: Vec<(i64, &str, Option<&str>, &str)> = vec![
        (10, "device/leading", Some("\0Edge"), "ignored"),
        (11, "device/internal", Some("Edge\0Switch"), "ignored"),
        (12, "device/trailing", Some("Edge\0"), "ignored"),
        (13, "device/nul-only", Some("\0"), "\0"),
        (14, "device/multi-nul", Some("\0\0\0"), "\0"),
        (15, "device/nul-fallback", Some("\0"), "  core  "),
        (16, "device/nul-two-candidates", Some("\0"), "\0"),
        (17, "", None, ""),
        (18, "device/unicode", Some("路由器\0核心"), "ignored"),
        (19, "device/nul-whitespace", Some("  \0  "), "  \0  "),
        (20, "device/valid-unicode", Some("Valid Ünicode"), "ignored"),
    ];
    let expected_names: Vec<(i64, &str)> = vec![
        (10, "Edge"),
        (11, "EdgeSwitch"),
        (12, "Edge"),
        (13, "device-device/nul-only"),
        (14, "device-device/multi-nul"),
        (15, "core"),
        (16, "device-device/nul-two-candidates"),
        (17, "device"),
        (18, "路由器核心"),
        (19, "device-device/nul-whitespace"),
        (20, "Valid Ünicode"),
    ];
    let interfaces: Vec<(i64, &str, &str, &str)> = vec![
        (100, "routeros:*1", "\0ether1", "ether1"),
        (101, "routeros:*2", "eth\0er2", "ether2"),
        (102, "routeros:*3", "\0", "routeros:*3"),
        (103, "\0", "\0", "port"),
        (104, "routeros:*5", "ether4\0", "ether4"),
        (105, "\0\0", "\0\0", "port"),
        (106, "routeros:*6", &boundary_port, boundary_label.as_str()),
        (107, "routeros:*7", "路由器\0核心", "路由器核心"),
        (108, "__aggregate__", "Aggregate", ""),
    ];
    let secret_name = device_password_slot("device/leading");

    {
        let mut conn = Connection::open(&database.0).unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        schema::create_v9_fixture(&conn).unwrap();
        let default_internal = conn
            .query_row(
                "SELECT id FROM workspaces WHERE name = 'Default'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap();
        for (id, device_id, display_name, fallback) in &routers {
            insert_managed_v9_router(&conn, *id, device_id, "Default", *display_name, fallback);
        }
        for (id, key, name, _) in &interfaces {
            insert_interface(&conn, *id, 10, key, name);
        }
        conn.execute(
            "INSERT INTO managed_device_config(router_id, router_type, host, port, scheme,
                 username, accept_invalid_certs, poll_interval_secs, onboarding_state, revision)
             VALUES(10, 'routeros', '192.0.2.1', 443, 'https', 'admin', 0, 3, 'complete', 4)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO encrypted_secrets(name, ciphertext, nonce, key_id, updated_at)
             VALUES(?1, x'0102', x'0304', 'fixture-key', 9)",
            [secret_name.as_str()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO traffic_samples(router_id, interface_id, started_at_ms, ended_at_ms,
                 duration_ms, download_bytes, upload_bytes, download_bps, upload_bps,
                 quality, source, created_at_ms)
             VALUES(10, 100, 1, 2, 1, 10, 5, 80, 40, 'exact', 'fixture', 2)",
            [],
        )
        .unwrap();

        schema::apply_migrations(&mut conn, 9, None).unwrap();
        assert_eq!(schema::user_version(&conn).unwrap(), 10);
        assert_eq!(
            conn.query_row("SELECT length(?1)", ["\0Edge"], |row| row.get::<_, i64>(0))
                .unwrap(),
            0,
            "SQLite length() must stop at the leading NUL"
        );

        let names: std::collections::HashMap<i64, String> = conn
            .prepare("SELECT router_id, name FROM network_assets ORDER BY router_id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(names.len(), expected_names.len());
        for (router_id, expected) in &expected_names {
            assert_eq!(names.get(router_id).map(String::as_str), Some(*expected));
        }
        for name in names.values() {
            assert!(!name.contains('\0'), "{name:?}");
            assert_eq!(name.trim(), name);
            assert!((1..=128).contains(&name.chars().count()), "{name:?}");
        }
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM network_assets
                 WHERE length(trim(name)) NOT BETWEEN 1 AND 128 OR name <> trim(name)",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            0
        );

        let ports: Vec<(i64, String, String, String)> = conn
            .prepare(
                "SELECT p.interface_id, p.label, i.interface_key, i.name
                 FROM asset_ports p JOIN router_interfaces i ON i.id = p.interface_id
                 ORDER BY p.interface_id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(ports.len(), interfaces.len() - 1);
        for row in &ports {
            let (_, key, source_name, expected_label) = interfaces
                .iter()
                .find(|(interface_id, _, _, _)| *interface_id == row.0)
                .unwrap();
            assert_eq!(row.1.as_str(), *expected_label);
            assert_eq!(row.2, *key);
            assert_eq!(row.3, *source_name);
            assert!(!row.1.contains('\0'));
            assert_eq!(row.1.trim(), row.1);
            assert!((1..=128).contains(&row.1.chars().count()), "{:?}", row.1);
        }
        assert!(ports
            .iter()
            .all(|row| row.1.chars().count() >= 1 && row.1.chars().count() <= 128));
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM asset_ports
                 WHERE length(label) NOT BETWEEN 1 AND 128 OR label <> trim(label)",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            0
        );

        let source_routers: Vec<(i64, String, Option<String>, String)> = conn
            .prepare(
                "SELECT id, internal_uuid, display_name, fallback_target
                 FROM routers WHERE id BETWEEN 10 AND 20 ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(source_routers.len(), routers.len());
        for ((id, device_id, display_name, fallback), row) in
            routers.iter().zip(source_routers.iter())
        {
            assert_eq!(*id, row.0);
            assert_eq!(*device_id, row.1);
            assert_eq!(*display_name, row.2.as_deref());
            assert_eq!(*fallback, row.3.as_str());
        }

        let source_interfaces: Vec<(i64, String, String)> = conn
            .prepare(
                "SELECT id, interface_key, name FROM router_interfaces
                 WHERE id BETWEEN 100 AND 108 ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(source_interfaces.len(), interfaces.len());
        for ((id, key, name, _), row) in interfaces.iter().zip(source_interfaces.iter()) {
            assert_eq!(*id, row.0);
            assert_eq!(*key, row.1.as_str());
            assert_eq!(*name, row.2.as_str());
        }

        let config: (String, i64, String) = conn
            .query_row(
                "SELECT host, revision, onboarding_state FROM managed_device_config
                 WHERE router_id = 10",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(config, ("192.0.2.1".into(), 4, "complete".into()));
        let secret: (Vec<u8>, Vec<u8>, String) = conn
            .query_row(
                "SELECT ciphertext, nonce, key_id FROM encrypted_secrets WHERE name = ?1",
                [secret_name.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(secret, (vec![1, 2], vec![3, 4], "fixture-key".into()));
        let sample: (i64, i64, i64) = conn
            .query_row(
                "SELECT router_id, interface_id, download_bytes FROM traffic_samples",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(sample, (10, 100, 10));

        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM workspace_devices", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
            routers.len() as i64
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM workspace_devices WHERE workspace_id <> ?1",
                [default_internal],
                |row| row.get::<_, i64>(0),
            )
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

    let conn = Connection::open(&database.0).unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    assert_eq!(schema::user_version(&conn).unwrap(), 10);
    let (name, label, display_name, interface_name): (String, String, String, String) = conn
        .query_row(
            "SELECT a.name, p.label, r.display_name, i.name
             FROM network_assets a
             JOIN routers r ON r.id = a.router_id
             JOIN asset_ports p ON p.asset_id = a.id
             JOIN router_interfaces i ON i.id = p.interface_id
             WHERE r.id = 10 AND p.interface_id = 100",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(name, "Edge");
    assert_eq!(label, "ether1");
    assert_eq!(display_name, "\0Edge");
    assert_eq!(interface_name, "\0ether1");
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        0
    );
}

#[test]
fn observed_port_projection_removes_nul_code_points() {
    let db = test_db();
    let workspace = default_workspace_id(&db);
    let registration = register(&db, "device/A", None);
    let binding = binding(&registration);
    let boundary_name = format!("{}\0 tail", "p".repeat(127));
    let boundary_label = "p".repeat(127);
    let cases: Vec<(&str, &str, &str)> = vec![
        ("routeros:*1", "\0ether1", "ether1"),
        ("routeros:*2", "eth\0er2", "ether2"),
        ("routeros:*3", "\0", "routeros:*3"),
        ("\0", "\0", "port"),
        ("routeros:*5", &boundary_name, boundary_label.as_str()),
        ("routeros:*6", "路由器\0核心", "路由器核心"),
    ];

    for (interface_key, name, expected_label) in &cases {
        let interface = db
            .upsert_router_interface(binding, interface_key, name, "wan", None, 100)
            .unwrap();
        assert!(db
            .project_observed_port(binding, interface.id, name, interface_key, 100)
            .unwrap());
        let page = db
            .list_ports(&workspace, &registration.asset_id, 20, None)
            .unwrap();
        let port = page
            .ports
            .iter()
            .find(|port| port.interface_key.as_deref() == Some(*interface_key))
            .unwrap();
        assert_eq!(port.label, *expected_label);
        assert!(!port.label.contains('\0'));
        assert_eq!(port.label.trim(), port.label);
        assert!((1..=128).contains(&port.label.chars().count()));
    }

    // Renaming through the same interface identity follows NUL removal and
    // keeps the observed port identity stable.
    let interface = db
        .upsert_router_interface(binding, "routeros:*1", "ne\0w", "wan", None, 200)
        .unwrap();
    db.project_observed_port(binding, interface.id, "ne\0w", "routeros:*1", 200)
        .unwrap();
    let page = db
        .list_ports(&workspace, &registration.asset_id, 20, None)
        .unwrap();
    assert_eq!(page.total, cases.len() as u64);
    let renamed = page
        .ports
        .iter()
        .find(|port| port.interface_key.as_deref() == Some("routeros:*1"))
        .unwrap();
    assert_eq!(renamed.label, "new");

    // Source interface rows keep the original NUL-bearing values.
    let conn = db.test_connection();
    let source: (String, String) = conn
        .query_row(
            "SELECT name, interface_key FROM router_interfaces WHERE id = ?1",
            [interface.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(source, ("ne\0w".into(), "routeros:*1".into()));
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM asset_ports
             WHERE length(label) NOT BETWEEN 1 AND 128 OR label <> trim(label)",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap(),
        0
    );
}

#[test]
fn asset_listing_avoids_unrelated_inventory() {
    use rusqlite::StatementStatus;

    let db = test_db();
    let empty = create_workspace(&db, "Empty");
    let small = create_workspace(&db, "Small");
    let other = create_workspace(&db, "Other");
    let small_member = register(&db, "device/small", Some(&small.workspace_id));
    let small_manual = db
        .create_unmanaged_asset(&small.workspace_id, new_asset("switch", "Small switch"), 30)
        .unwrap();
    let conn = db.test_connection();
    let empty_internal = internal_workspace_id(&conn, &empty.workspace_id);
    let small_internal = internal_workspace_id(&conn, &small.workspace_id);
    let other_internal = internal_workspace_id(&conn, &other.workspace_id);
    seed_unmanaged_assets(&conn, other_internal, 20_000, "unrelated");

    let plan = query_plan(&conn, ASSET_PAGE_SELECT, 3);
    assert!(
        plan.contains("idx_workspace_devices_workspace"),
        "managed candidates must start at the membership index: {plan}"
    );
    assert!(
        plan.contains("idx_network_assets_workspace"),
        "unmanaged candidates must start at the workspace index: {plan}"
    );
    assert!(
        !plan.contains("SCAN a2") && !plan.contains("SCAN a3"),
        "neither ownership branch may scan the global asset table: {plan}"
    );

    for (label, workspace_internal, expected_rows) in
        [("empty", empty_internal, 0), ("small", small_internal, 2)]
    {
        let mut statement = conn.prepare(ASSET_PAGE_SELECT).unwrap();
        let rows = statement
            .query_map(
                params![workspace_internal, Option::<&str>::None, 501_i64],
                |row| row.get::<_, String>(1),
            )
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let fullscan = statement.get_status(StatementStatus::FullscanStep);
        let vm_steps = statement.get_status(StatementStatus::VmStep);
        assert_eq!(rows.len(), expected_rows, "{label}");
        assert_eq!(fullscan, 0, "{label} plan: {plan}");
        assert!(vm_steps < 2_000, "{label} vm_steps={vm_steps} plan: {plan}");
    }
    drop(conn);

    let page = db.list_assets(&empty.workspace_id, 500, None).unwrap();
    assert!(page.assets.is_empty());
    assert_eq!(page.total, 0);
    assert!(page.complete);
    assert_eq!(page.next_after_asset_id, None);

    let page = db.list_assets(&small.workspace_id, 500, None).unwrap();
    assert_eq!(page.total, 2);
    assert_eq!(page.assets.len(), 2);
    assert!(page.complete);
    let mut returned = page
        .assets
        .iter()
        .map(|asset| asset.asset_id.clone())
        .collect::<Vec<_>>();
    returned.sort();
    let mut expected = vec![small_member.asset_id.clone(), small_manual.asset_id.clone()];
    expected.sort();
    assert_eq!(returned, expected);
    assert!(page
        .assets
        .iter()
        .all(|asset| asset.workspace_id == small.workspace_id));
}

#[test]
fn workspace_asset_counts_are_workspace_local() {
    let db = test_db();
    let target = create_workspace(&db, "Empty target");
    let other = create_workspace(&db, "Unrelated");
    {
        let conn = db.test_connection();
        let other_internal = internal_workspace_id(&conn, &other.workspace_id);
        seed_unmanaged_assets(&conn, other_internal, 20_000, "unrelated-unmanaged");
        seed_managed_assets(
            &conn,
            other_internal,
            1_000_000,
            20_000,
            "unrelated-managed",
        );

        let count_plan = query_plan(&conn, WORKSPACE_ASSET_COUNT_SELECT, 1);
        assert!(
            count_plan.contains("idx_network_assets_workspace"),
            "unmanaged count must use the Workspace index: {count_plan}"
        );
        assert!(
            count_plan.contains("idx_workspace_devices_workspace"),
            "managed count must use the membership index: {count_plan}"
        );
        let page_plan = query_plan(&conn, ASSET_PAGE_SELECT, 3);
        assert!(
            page_plan.contains("idx_network_assets_workspace")
                && page_plan.contains("idx_workspace_devices_workspace"),
            "both listing branches must stay index-driven: {page_plan}"
        );
        assert!(
            !page_plan.contains("SCAN a2") && !page_plan.contains("SCAN a3"),
            "listing branches must not scan the global asset table: {page_plan}"
        );
    }

    let (page, traces) = capture_statements(&db, || {
        db.list_assets(&target.workspace_id, 500, None).unwrap()
    });
    assert!(page.assets.is_empty());
    assert_eq!(page.total, 0);
    assert!(page.complete);
    assert_eq!(page.next_after_asset_id, None);
    let count_trace = captured(&traces, WORKSPACE_ASSET_COUNT_SELECT);
    assert_eq!(count_trace.fullscan_steps, 0);
    assert!(
        count_trace.vm_steps < 500,
        "asset count walked unrelated inventory: {count_trace:?}"
    );
    let page_trace = captured(&traces, ASSET_PAGE_SELECT);
    assert_eq!(page_trace.fullscan_steps, 0);
    assert!(
        page_trace.vm_steps < 2_000,
        "asset page walked unrelated inventory: {page_trace:?}"
    );
    let unscaled_steps = count_trace.vm_steps;

    let (count, traces) = capture_statements(&db, || {
        db.workspace_asset_count(&target.workspace_id).unwrap()
    });
    assert_eq!(count, 0);
    let count_trace = captured(&traces, WORKSPACE_ASSET_COUNT_SELECT);
    assert_eq!(count_trace.fullscan_steps, 0);
    assert!(count_trace.vm_steps < 500, "{count_trace:?}");

    let (count, _) = capture_statements(&db, || {
        db.assets_in_workspace(&target.workspace_id).unwrap()
    });
    assert_eq!(count, 0);

    let (summaries, traces) = capture_statements(&db, || db.list_workspace_summaries().unwrap());
    assert_eq!(summaries.len(), 3);
    let summary_trace = traces
        .iter()
        .find(|trace| trace.sql.contains("FROM workspaces w"))
        .expect("workspace summary query was not executed");
    let summary_plan = {
        let conn = db.test_connection();
        query_plan(&conn, &summary_trace.sql, 1)
    };
    assert!(
        summary_plan.contains("idx_network_assets_workspace"),
        "summary unmanaged count must use the Workspace index: {summary_plan}"
    );
    let target_summary = summaries
        .iter()
        .find(|summary| summary.workspace.workspace_id == target.workspace_id)
        .unwrap();
    assert_eq!(target_summary.asset_count, 0);
    assert_eq!(target_summary.device_count, 0);
    let other_summary = summaries
        .iter()
        .find(|summary| summary.workspace.workspace_id == other.workspace_id)
        .unwrap();
    // Summary counts for other Workspaces are legitimately proportional to
    // their own inventory; only the target's count must stay zero here.
    assert_eq!(other_summary.asset_count, 40_000);
    assert_eq!(other_summary.device_count, 20_000);

    {
        let conn = db.test_connection();
        let other_internal = internal_workspace_id(&conn, &other.workspace_id);
        seed_unmanaged_assets(&conn, other_internal, 20_000, "unrelated-unmanaged-double");
    }
    let (page, traces) = capture_statements(&db, || {
        db.list_assets(&target.workspace_id, 500, None).unwrap()
    });
    assert!(page.assets.is_empty());
    assert_eq!(page.total, 0);
    let doubled_steps = captured(&traces, WORKSPACE_ASSET_COUNT_SELECT).vm_steps;
    assert!(
        doubled_steps <= unscaled_steps + 100,
        "count work grew with unrelated inventory: {unscaled_steps} -> {doubled_steps}"
    );

    let ephemeral = create_workspace(&db, "Ephemeral");
    let (created, traces) = capture_statements(&db, || {
        db.create_unmanaged_asset(&ephemeral.workspace_id, new_asset("switch", "Admitted"), 40)
            .unwrap()
    });
    assert_eq!(created.workspace_id, ephemeral.workspace_id);
    assert!(
        total_vm_steps(&traces) < 5_000,
        "asset admission counted unrelated inventory: {} vm steps",
        total_vm_steps(&traces)
    );

    let deletable = create_workspace(&db, "Deletable");
    let revision = db
        .get_workspace(&deletable.workspace_id)
        .unwrap()
        .unwrap()
        .revision;
    let (_, traces) = capture_statements(&db, || {
        db.delete_workspace(&deletable.workspace_id, revision)
            .unwrap()
    });
    assert!(
        total_vm_steps(&traces) < 5_000,
        "workspace deletion counted unrelated inventory: {} vm steps",
        total_vm_steps(&traces)
    );
    assert!(db.get_workspace(&deletable.workspace_id).unwrap().is_none());
}

#[test]
fn asset_listing_pages_mixed_ownership_without_duplicates() {
    let db = test_db();
    let target = create_workspace(&db, "Target");
    let other = create_workspace(&db, "Other");
    let managed = [
        register(&db, "device/A", Some(&target.workspace_id)),
        register(&db, "device/B", Some(&target.workspace_id)),
    ];
    let mut expected = managed
        .iter()
        .map(|registration| registration.asset_id.clone())
        .collect::<Vec<_>>();
    for name in ["Zulu", "Alpha", "Mike"] {
        expected.push(
            db.create_unmanaged_asset(&target.workspace_id, new_asset("switch", name), 30)
                .unwrap()
                .asset_id,
        );
    }
    {
        let conn = db.test_connection();
        let other_internal = internal_workspace_id(&conn, &other.workspace_id);
        seed_unmanaged_assets(&conn, other_internal, 20_000, "pagination-unmanaged");
        seed_managed_assets(
            &conn,
            other_internal,
            1_000_000,
            20_000,
            "pagination-managed",
        );
    }
    expected.sort();

    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let page = db
            .list_assets(&target.workspace_id, 2, cursor.as_deref())
            .unwrap();
        assert_eq!(page.total, expected.len() as u64);
        assert!(page.assets.len() <= 2);
        assert!(page
            .assets
            .iter()
            .all(|asset| asset.workspace_id == target.workspace_id));
        assert!(page
            .assets
            .windows(2)
            .all(|pair| pair[0].asset_id < pair[1].asset_id));
        for asset in &page.assets {
            assert!(
                !seen.contains(&asset.asset_id),
                "duplicate {}",
                asset.asset_id
            );
            seen.push(asset.asset_id.clone());
        }
        if page.complete {
            assert_eq!(page.next_after_asset_id, None);
            break;
        }
        let next = page
            .next_after_asset_id
            .expect("incomplete pages carry a cursor");
        assert_eq!(next.as_str(), page.assets.last().unwrap().asset_id.as_str());
        cursor = Some(next);
    }
    assert_eq!(seen, expected);
    assert_eq!(
        db.assets_in_workspace(&target.workspace_id).unwrap(),
        expected.len() as u64
    );

    let (first, traces) = capture_statements(&db, || {
        db.list_assets(&target.workspace_id, 1, None).unwrap()
    });
    assert_eq!(first.assets.len(), 1);
    assert_eq!(first.total, expected.len() as u64);
    assert!(!first.complete);
    let count_trace = captured(&traces, WORKSPACE_ASSET_COUNT_SELECT);
    assert_eq!(count_trace.fullscan_steps, 0);
    assert!(
        count_trace.vm_steps < 500,
        "mixed asset count walked unrelated inventory: {count_trace:?}"
    );
    let page_trace = captured(&traces, ASSET_PAGE_SELECT);
    assert_eq!(page_trace.fullscan_steps, 0);
    assert!(
        page_trace.vm_steps < 2_000,
        "mixed asset page walked unrelated inventory: {page_trace:?}"
    );
    let rest = db
        .list_assets(
            &target.workspace_id,
            10,
            first.next_after_asset_id.as_deref(),
        )
        .unwrap();
    assert_eq!(rest.assets.len(), expected.len() - 1);
    assert!(rest.complete);
    assert_eq!(rest.assets[0].asset_id, expected[1]);
}

#[test]
fn move_guard_uses_endpoint_indexes_and_preserves_state() {
    use rusqlite::StatementStatus;

    let db = test_db();
    let default = default_workspace_id(&db);
    let target = create_workspace(&db, "Target");
    let other = create_workspace(&db, "Other");
    let registration = register(&db, "device/A", None);
    let manual = db
        .create_unmanaged_asset(&default, new_asset("switch", "Manual"), 30)
        .unwrap();

    let conn = db.test_connection();
    let other_internal = internal_workspace_id(&conn, &other.workspace_id);
    let target_internal = internal_workspace_id(&conn, &target.workspace_id);
    seed_unmanaged_assets(&conn, other_internal, 2, "guard");
    let (unrelated_source, unrelated_target): (i64, i64) = conn
        .query_row(
            "SELECT MIN(id), MAX(id) FROM network_assets
             WHERE workspace_id = ?1 AND router_id IS NULL",
            [other_internal],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    seed_links(
        &conn,
        other_internal,
        unrelated_source,
        unrelated_target,
        20_000,
        "unrelated-link",
    );

    let plan = query_plan(&conn, DEVICE_LINK_GUARD_SELECT, 1);
    assert!(
        plan.contains("idx_topology_links_source_asset"),
        "source endpoint must use its index: {plan}"
    );
    assert!(
        plan.contains("idx_topology_links_target_asset"),
        "target endpoint must use its index: {plan}"
    );
    assert!(
        !plan.contains("SCAN l"),
        "the guard must not scan the global link table: {plan}"
    );
    let mut statement = conn.prepare(DEVICE_LINK_GUARD_SELECT).unwrap();
    let linked = statement
        .query_row([registration.router_id], |row| row.get::<_, bool>(0))
        .unwrap();
    let guard_fullscan = statement.get_status(StatementStatus::FullscanStep);
    let guard_vm = statement.get_status(StatementStatus::VmStep);
    assert!(!linked);
    assert_eq!(guard_fullscan, 0, "plan: {plan}");
    assert!(guard_vm < 1_000, "guard vm_steps={guard_vm} plan: {plan}");
    drop(statement);

    // The trigger executes inside the membership UPDATE. Its scan counters
    // are reported on the prepared UPDATE statement.
    conn.execute_batch("BEGIN").unwrap();
    let (changed, trigger_fullscan, trigger_vm) = {
        let mut update = conn
            .prepare("UPDATE workspace_devices SET workspace_id = ?1 WHERE router_id = ?2")
            .unwrap();
        let changed = update
            .execute(params![target_internal, registration.router_id])
            .unwrap();
        (
            changed,
            update.get_status(StatementStatus::FullscanStep),
            update.get_status(StatementStatus::VmStep),
        )
    };
    conn.execute_batch("ROLLBACK").unwrap();
    assert_eq!(changed, 1);
    assert_eq!(trigger_fullscan, 0, "trigger plan: {plan}");
    assert!(
        trigger_vm < 1_000,
        "trigger vm_steps={trigger_vm} plan: {plan}"
    );
    drop(conn);

    db.put_layout(
        &default,
        "default",
        LayoutUpdate {
            expected_revision: 0,
            viewport_x: 0.0,
            viewport_y: 0.0,
            viewport_zoom: 1.0,
            positions: vec![
                LayoutPosition {
                    asset_id: registration.asset_id.clone(),
                    x: 1.0,
                    y: 1.0,
                },
                LayoutPosition {
                    asset_id: manual.asset_id.clone(),
                    x: 2.0,
                    y: 2.0,
                },
            ],
        },
        30,
    )
    .unwrap();

    let asset_endpoint = |asset: &str| LinkEndpoint {
        asset_id: asset.to_string(),
        port_id: None,
    };
    // Target endpoint of the link.
    let target_link = db
        .create_manual_link(
            &default,
            NewLink {
                source: &asset_endpoint(&manual.asset_id),
                target: &asset_endpoint(&registration.asset_id),
                relation: "physical",
                layer: None,
                label: None,
                notes: None,
            },
            30,
        )
        .unwrap();
    assert!(matches!(
        db.move_device(&target.workspace_id, "device/A", 40)
            .unwrap_err(),
        WorkspaceError::DeviceHasLinks
    ));
    assert_eq!(
        db.workspace_for_device("device/A")
            .unwrap()
            .unwrap()
            .workspace_id,
        default
    );
    assert_eq!(db.get_layout(&default, "default").unwrap().stored_count, 2);
    assert_eq!(db.list_links(&default, 10, None).unwrap().total, 1);

    // Source endpoint and a second incident link.
    let source_link = db
        .create_manual_link(
            &default,
            NewLink {
                source: &asset_endpoint(&registration.asset_id),
                target: &asset_endpoint(&manual.asset_id),
                relation: "physical",
                layer: None,
                label: None,
                notes: None,
            },
            30,
        )
        .unwrap();
    assert!(matches!(
        db.move_device(&target.workspace_id, "device/A", 40)
            .unwrap_err(),
        WorkspaceError::DeviceHasLinks
    ));
    {
        let conn = db.test_connection();
        let error = conn
            .execute(
                "UPDATE workspace_devices SET workspace_id = ?1 WHERE router_id = ?2",
                params![target_internal, registration.router_id],
            )
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("device asset has topology links"),
            "{error}"
        );
    }
    assert_eq!(
        db.workspace_for_device("device/A")
            .unwrap()
            .unwrap()
            .workspace_id,
        default
    );
    assert_eq!(db.get_layout(&default, "default").unwrap().stored_count, 2);
    assert_eq!(db.list_links(&default, 10, None).unwrap().total, 2);

    // Same-target moves stay idempotent even while links exist.
    db.move_device(&default, "device/A", 50).unwrap();
    assert_eq!(
        db.workspace_for_device("device/A")
            .unwrap()
            .unwrap()
            .workspace_id,
        default
    );
    assert_eq!(db.get_layout(&default, "default").unwrap().stored_count, 2);

    db.delete_link(&default, &target_link.link_id, 0).unwrap();
    db.delete_link(&default, &source_link.link_id, 0).unwrap();
    db.move_device(&target.workspace_id, "device/A", 60)
        .unwrap();
    assert_eq!(
        db.workspace_for_device("device/A")
            .unwrap()
            .unwrap()
            .workspace_id,
        target.workspace_id
    );
    let source_layout = db.get_layout(&default, "default").unwrap();
    assert_eq!(source_layout.stored_count, 1);
    assert_eq!(source_layout.positions[0].asset_id, manual.asset_id);
    assert_eq!(
        db.get_layout(&target.workspace_id, "default")
            .unwrap()
            .asset_count,
        1
    );
    assert_eq!(
        raw_count(&db, "topology_links"),
        20_000,
        "unrelated links must survive the move"
    );
}

#[test]
fn referenced_port_deletion_persists_partial_null_endpoint() {
    let database = TempDatabase::new("port-delete");
    let (workspace_id, asset_a, asset_b, port_a, port_b, link_id) = {
        let db = TrafficDb::open(&database.0).unwrap();
        let workspace = default_workspace_id(&db);
        let a = db
            .create_unmanaged_asset(&workspace, new_asset("switch", "A"), 30)
            .unwrap();
        let b = db
            .create_unmanaged_asset(&workspace, new_asset("switch", "B"), 30)
            .unwrap();
        let port_a = db
            .create_manual_port(
                &workspace,
                &a.asset_id,
                NewPort {
                    label: "a1",
                    medium: Some("copper"),
                    notes: None,
                },
                30,
            )
            .unwrap();
        let port_b = db
            .create_manual_port(
                &workspace,
                &b.asset_id,
                NewPort {
                    label: "b1",
                    medium: Some("copper"),
                    notes: None,
                },
                30,
            )
            .unwrap();
        let link = db
            .create_manual_link(
                &workspace,
                NewLink {
                    source: &LinkEndpoint {
                        asset_id: a.asset_id.clone(),
                        port_id: Some(port_a.port_id.clone()),
                    },
                    target: &LinkEndpoint {
                        asset_id: b.asset_id.clone(),
                        port_id: Some(port_b.port_id.clone()),
                    },
                    relation: "physical",
                    layer: Some("physical"),
                    label: Some("kept"),
                    notes: Some("metadata"),
                },
                30,
            )
            .unwrap();
        assert_eq!(
            link.source.port_id.as_deref(),
            Some(port_a.port_id.as_str())
        );
        assert_eq!(
            link.target.port_id.as_deref(),
            Some(port_b.port_id.as_str())
        );

        // Delete the port while the link still references it.
        db.delete_port(&workspace, &a.asset_id, &port_a.port_id, 0)
            .unwrap();
        let page = db.list_links(&workspace, 10, None).unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.links[0].source.port_id, None);
        assert_eq!(
            page.links[0].target.port_id.as_deref(),
            Some(port_b.port_id.as_str())
        );
        (
            workspace,
            a.asset_id,
            b.asset_id,
            port_a.port_id,
            port_b.port_id,
            link.link_id,
        )
    };

    let db = TrafficDb::open(&database.0).unwrap();
    let page = db.list_links(&workspace_id, 10, None).unwrap();
    assert_eq!(page.total, 1);
    let link = &page.links[0];
    assert_eq!(link.link_id, link_id);
    assert_eq!(link.source.asset_id, asset_a);
    assert_eq!(link.target.asset_id, asset_b);
    assert_eq!(link.source.port_id, None);
    assert_eq!(link.target.port_id.as_deref(), Some(port_b.as_str()));
    assert_eq!(link.relation, "physical");
    assert_eq!(link.layer, "physical");
    assert_eq!(link.provenance, "manual");
    assert_eq!(link.label.as_deref(), Some("kept"));
    assert_eq!(link.notes.as_deref(), Some("metadata"));
    assert_eq!(link.revision, 0);

    let source_ports = db.list_ports(&workspace_id, &asset_a, 10, None).unwrap();
    assert_eq!(source_ports.total, 0);
    let target_ports = db.list_ports(&workspace_id, &asset_b, 10, None).unwrap();
    assert_eq!(target_ports.total, 1);
    assert_eq!(target_ports.ports[0].port_id, port_b);
    let conn = db.test_connection();
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM asset_ports WHERE port_id = ?1",
            [port_a.as_str()],
            |row| row.get::<_, i64>(0),
        )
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

// ── RV-021 paged snapshots and overview ────────────────────────────

fn create_asset(
    db: &TrafficDb,
    workspace_id: &str,
    kind: &str,
    name: &str,
) -> super::topology::NetworkAsset {
    db.create_unmanaged_asset(workspace_id, new_asset(kind, name), 30)
        .unwrap()
}

fn create_link(
    db: &TrafficDb,
    workspace_id: &str,
    source: &str,
    target: &str,
) -> super::topology::TopologyLink {
    let source = LinkEndpoint {
        asset_id: source.to_string(),
        port_id: None,
    };
    let target = LinkEndpoint {
        asset_id: target.to_string(),
        port_id: None,
    };
    db.create_manual_link(
        workspace_id,
        NewLink {
            source: &source,
            target: &target,
            relation: "physical",
            layer: None,
            label: None,
            notes: None,
        },
        40,
    )
    .unwrap()
}

fn asset_by_id<'a>(
    snapshot: &'a super::topology::GraphSnapshot,
    asset_id: &str,
) -> &'a super::topology::NetworkAsset {
    snapshot
        .assets
        .iter()
        .find(|asset| asset.asset_id == asset_id)
        .expect("returned asset")
}

#[test]
fn snapshot_pages_assets_and_derives_completeness_from_the_response() {
    let db = test_db();
    let empty = create_workspace(&db, "Empty");
    let empty_snapshot = db
        .topology_snapshot(&empty.workspace_id, 500, None, 2000, &Default::default())
        .unwrap();
    assert_eq!(empty_snapshot.asset_total, 0);
    assert_eq!(empty_snapshot.link_total, 0);
    assert!(empty_snapshot.assets.is_empty());
    assert!(empty_snapshot.links.is_empty());
    assert!(empty_snapshot.asset_refs.is_empty());
    assert!(!empty_snapshot.has_more);
    assert!(empty_snapshot.links_complete);
    assert!(empty_snapshot.graph_complete);
    assert_eq!(empty_snapshot.layout.asset_count, 0);
    assert_eq!(empty_snapshot.layout.stored_count, 0);
    assert!(empty_snapshot.layout.complete);

    let workspace = create_workspace(&db, "Mixed");
    let first = create_asset(&db, &workspace.workspace_id, "switch", "First");
    let second = create_asset(&db, &workspace.workspace_id, "server", "Second");
    let third = create_asset(&db, &workspace.workspace_id, "host", "Third");
    create_link(
        &db,
        &workspace.workspace_id,
        &first.asset_id,
        &second.asset_id,
    );
    create_link(
        &db,
        &workspace.workspace_id,
        &second.asset_id,
        &third.asset_id,
    );

    let first_page = db
        .topology_snapshot(&workspace.workspace_id, 2, None, 2000, &Default::default())
        .unwrap();
    assert_eq!(first_page.asset_total, 3);
    assert_eq!(first_page.link_total, 2);
    assert_eq!(first_page.assets.len(), 2);
    assert!(first_page.has_more);
    assert!(!first_page.graph_complete);
    assert!(first_page.links_complete);
    let cursor = first_page
        .next_after_asset_id
        .clone()
        .expect("a truncated asset page has a continuation");
    assert_eq!(
        first_page
            .assets
            .last()
            .map(|asset| asset.asset_id.as_str()),
        Some(cursor.as_str())
    );

    let second_page = db
        .topology_snapshot(
            &workspace.workspace_id,
            2,
            Some(&cursor),
            2000,
            &Default::default(),
        )
        .unwrap();
    assert_eq!(second_page.asset_total, 3);
    assert_eq!(second_page.assets.len(), 1);
    assert!(!second_page.has_more);
    assert!(second_page.next_after_asset_id.is_none());
    // One page never contains every asset, so it never claims the graph.
    assert!(!second_page.graph_complete);
    assert!(second_page.links_complete);

    let mut traversed = first_page
        .assets
        .iter()
        .chain(second_page.assets.iter())
        .map(|asset| asset.asset_id.clone())
        .collect::<Vec<_>>();
    traversed.sort();
    let mut expected = vec![
        first.asset_id.clone(),
        second.asset_id.clone(),
        third.asset_id.clone(),
    ];
    expected.sort();
    assert_eq!(traversed, expected);

    let complete = db
        .topology_snapshot(
            &workspace.workspace_id,
            500,
            None,
            2000,
            &Default::default(),
        )
        .unwrap();
    assert_eq!(complete.assets.len(), 3);
    assert!(!complete.has_more);
    assert!(complete.links_complete);
    assert!(complete.graph_complete);
    assert_eq!(complete.links.len(), 2);
    assert!(complete.asset_refs.is_empty());
}

#[test]
fn snapshot_returns_incident_links_offpage_refs_and_link_completeness() {
    let db = test_db();
    let workspace = create_workspace(&db, "Triangle");
    let a = create_asset(&db, &workspace.workspace_id, "switch", "A");
    let b = create_asset(&db, &workspace.workspace_id, "switch", "B");
    let c = create_asset(&db, &workspace.workspace_id, "switch", "C");
    create_link(&db, &workspace.workspace_id, &a.asset_id, &b.asset_id);
    create_link(&db, &workspace.workspace_id, &b.asset_id, &c.asset_id);
    create_link(&db, &workspace.workspace_id, &a.asset_id, &c.asset_id);

    let page = db
        .topology_snapshot(&workspace.workspace_id, 2, None, 2000, &Default::default())
        .unwrap();
    let page_ids = page
        .assets
        .iter()
        .map(|asset| asset.asset_id.clone())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(page_ids.len(), 2);
    assert_eq!(page.link_total, 3);
    assert_eq!(page.links.len(), 3);
    assert!(page.links_complete);
    // Every returned link touches the page, and every endpoint is resolvable
    // either from the asset page or from the reference list.
    let ref_ids = page
        .asset_refs
        .iter()
        .map(|reference| reference.asset_id.clone())
        .collect::<Vec<_>>();
    let mut sorted_refs = ref_ids.clone();
    sorted_refs.sort();
    sorted_refs.dedup();
    assert_eq!(ref_ids, sorted_refs);
    for link in &page.links {
        assert!(
            page_ids.contains(&link.source.asset_id) || page_ids.contains(&link.target.asset_id),
            "incident link has no endpoint on the page"
        );
        for endpoint in [&link.source, &link.target] {
            assert!(
                page_ids.contains(&endpoint.asset_id) || ref_ids.contains(&endpoint.asset_id),
                "endpoint {} is neither on the page nor referenced",
                endpoint.asset_id
            );
        }
    }
    assert_eq!(ref_ids.len(), 1);
    let missing = [&a, &b, &c]
        .into_iter()
        .find(|asset| !page_ids.contains(&asset.asset_id))
        .expect("one asset is off the page");
    assert_eq!(ref_ids[0], missing.asset_id);
    let full = db
        .topology_snapshot(
            &workspace.workspace_id,
            500,
            None,
            2000,
            &Default::default(),
        )
        .unwrap();
    assert_eq!(
        page.asset_refs[0].name,
        asset_by_id(&full, &missing.asset_id).name
    );

    let truncated = db
        .topology_snapshot(&workspace.workspace_id, 2, None, 1, &Default::default())
        .unwrap();
    assert_eq!(truncated.links.len(), 1);
    assert!(!truncated.links_complete);
    assert!(!truncated.graph_complete);
    for link in &truncated.links {
        for endpoint in [&link.source, &link.target] {
            assert!(
                page_ids.contains(&endpoint.asset_id)
                    || truncated
                        .asset_refs
                        .iter()
                        .any(|reference| reference.asset_id == endpoint.asset_id),
                "truncated page lost an endpoint reference"
            );
        }
    }
}

#[test]
fn snapshot_layout_positions_are_limited_to_the_returned_assets() {
    let db = test_db();
    let workspace = create_workspace(&db, "Layout page");
    let a = create_asset(&db, &workspace.workspace_id, "switch", "A");
    let b = create_asset(&db, &workspace.workspace_id, "switch", "B");
    let c = create_asset(&db, &workspace.workspace_id, "switch", "C");
    let positions = vec![
        LayoutPosition {
            asset_id: a.asset_id.clone(),
            x: 1.0,
            y: 2.0,
        },
        LayoutPosition {
            asset_id: b.asset_id.clone(),
            x: 3.0,
            y: 4.0,
        },
        LayoutPosition {
            asset_id: c.asset_id.clone(),
            x: 5.0,
            y: 6.0,
        },
    ];
    db.put_layout(
        &workspace.workspace_id,
        "default",
        LayoutUpdate {
            expected_revision: 0,
            viewport_x: 10.0,
            viewport_y: 20.0,
            viewport_zoom: 1.0,
            positions,
        },
        50,
    )
    .unwrap();

    let page = db
        .topology_snapshot(&workspace.workspace_id, 2, None, 2000, &Default::default())
        .unwrap();
    assert_eq!(page.layout.stored_count, 3);
    assert_eq!(page.layout.asset_count, 3);
    assert!(page.layout.complete);
    assert!(!page.layout.positions.is_empty());
    assert!(page.layout.positions.len() <= 2);
    let page_ids = page
        .assets
        .iter()
        .map(|asset| asset.asset_id.as_str())
        .collect::<std::collections::HashSet<_>>();
    for position in &page.layout.positions {
        assert!(
            page_ids.contains(position.asset_id.as_str()),
            "snapshot leaked a position for an off-page asset"
        );
    }

    let full = db
        .topology_snapshot(
            &workspace.workspace_id,
            500,
            None,
            2000,
            &Default::default(),
        )
        .unwrap();
    assert_eq!(full.layout.positions.len(), 3);
}

#[test]
fn snapshot_is_one_consistent_database_state_across_concurrent_mutations() {
    let directory = std::env::temp_dir().join(format!(
        "routerview-snapshot-consistency-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("routerview.db");
    let db = TrafficDb::open(&path).unwrap();
    let workspace = create_workspace(&db, "Consistency");
    let a = create_asset(&db, &workspace.workspace_id, "switch", "A");
    let b = create_asset(&db, &workspace.workspace_id, "switch", "B");
    let link = create_link(&db, &workspace.workspace_id, &a.asset_id, &b.asset_id);
    let workspace_internal = {
        let conn = db.test_connection();
        internal_workspace_id(&conn, &workspace.workspace_id)
    };

    let writer_path = path.clone();
    let deleted_link = link.link_id.clone();
    db.hooks.set_before_snapshot_links(Some(Arc::new(move || {
        let writer = Connection::open(&writer_path).unwrap();
        writer.busy_timeout(Duration::from_secs(5)).unwrap();
        writer.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        writer
            .execute(
                "INSERT INTO network_assets(asset_id, router_id, workspace_id, kind, name,
                         revision, created_at_ms, updated_at_ms)
                     VALUES('concurrent-asset', NULL, ?1, 'host', 'Concurrent host', 0, 5, 5)",
                [workspace_internal],
            )
            .unwrap();
        writer
            .execute(
                "DELETE FROM topology_links WHERE link_id = ?1",
                [deleted_link.as_str()],
            )
            .unwrap();
    })));

    let snapshot = db
        .topology_snapshot(
            &workspace.workspace_id,
            500,
            None,
            2000,
            &Default::default(),
        )
        .unwrap();
    assert_eq!(snapshot.asset_total, 2);
    assert_eq!(snapshot.assets.len(), 2);
    assert_eq!(snapshot.link_total, 1);
    assert_eq!(snapshot.links.len(), 1);
    assert_eq!(snapshot.layout.asset_count, 2);
    assert!(snapshot.graph_complete);

    // The other connection committed while the read transaction was open, so a
    // fresh snapshot observes the mutation the first snapshot had to hide.
    let after = db
        .topology_snapshot(
            &workspace.workspace_id,
            500,
            None,
            2000,
            &Default::default(),
        )
        .unwrap();
    assert_eq!(after.asset_total, 3);
    assert_eq!(after.assets.len(), 3);
    assert_eq!(after.link_total, 0);
    assert!(after.links.is_empty());
    assert!(after.graph_complete);

    drop(db);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn snapshot_queries_stay_indexed_and_bounded_with_unrelated_inventory() {
    let db = test_db();
    let small = create_workspace(&db, "Small graph");
    let other = create_workspace(&db, "Unrelated graph");
    let a = create_asset(&db, &small.workspace_id, "switch", "A");
    let b = create_asset(&db, &small.workspace_id, "switch", "B");
    create_link(&db, &small.workspace_id, &a.asset_id, &b.asset_id);

    let conn = db.test_connection();
    let other_internal = internal_workspace_id(&conn, &other.workspace_id);
    seed_unmanaged_assets(&conn, other_internal, 20_000, "unrelated");
    let endpoints = conn
        .prepare("SELECT id FROM network_assets WHERE workspace_id = ?1 ORDER BY id LIMIT 2")
        .unwrap()
        .query_map([other_internal], |row| row.get::<_, i64>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    seed_links(
        &conn,
        other_internal,
        endpoints[0],
        endpoints[1],
        20_000,
        "unrelated-link",
    );
    let asset_plan = query_plan(&conn, ASSET_PAGE_SELECT, 3);
    let incident_sql = snapshot_incident_links_sql(2);
    let incident_plan = query_plan(&conn, &incident_sql, 4);
    drop(conn);

    assert!(
        incident_plan.contains("idx_topology_links_source_asset"),
        "source endpoint lookup must use its index: {incident_plan}"
    );
    assert!(
        incident_plan.contains("idx_topology_links_target_asset"),
        "target endpoint lookup must use its index: {incident_plan}"
    );
    assert!(
        !incident_plan.contains("SCAN l2") && !incident_plan.contains("SCAN l3"),
        "incident link discovery may not scan the link table: {incident_plan}"
    );
    assert!(
        !asset_plan.contains("SCAN a2") && !asset_plan.contains("SCAN a3"),
        "asset discovery may not scan the global asset table: {asset_plan}"
    );

    let (snapshot, traces) = capture_statements(&db, || {
        db.topology_snapshot(&small.workspace_id, 500, None, 2000, &Default::default())
            .unwrap()
    });
    assert_eq!(snapshot.assets.len(), 2);
    assert_eq!(snapshot.links.len(), 1);
    assert!(snapshot.graph_complete);
    let asset_page = captured(&traces, ASSET_PAGE_SELECT);
    assert_eq!(asset_page.fullscan_steps, 0, "plan: {asset_plan}");
    assert!(
        asset_page.vm_steps < 2_000,
        "asset page ran {} vm steps; plan: {asset_plan}",
        asset_page.vm_steps
    );
    let incident = captured(&traces, &incident_sql);
    assert_eq!(incident.fullscan_steps, 0, "plan: {incident_plan}");
    assert!(
        incident.vm_steps < 2_000,
        "incident link lookup ran {} vm steps; plan: {incident_plan}",
        incident.vm_steps
    );
    assert!(
        traces.len() < 20,
        "snapshot issued {} statements, which is not bounded: {:#?}",
        traces.len(),
        traces
            .iter()
            .map(|trace| trace.sql.as_str())
            .collect::<Vec<_>>()
    );
}

#[test]
fn snapshot_and_layout_reads_observe_cancellation_and_deadlines() {
    let db = test_db();
    let workspace = create_workspace(&db, "Control");
    create_asset(&db, &workspace.workspace_id, "switch", "A");

    let cancelled = Arc::new(AtomicBool::new(true));
    let control =
        TopologyQueryControl::with_deadline(cancelled, Instant::now() + Duration::from_secs(30));
    assert!(matches!(
        db.topology_snapshot(&workspace.workspace_id, 10, None, 10, &control),
        Err(TopologyError::Cancelled)
    ));
    assert!(matches!(
        db.list_assets_controlled(&workspace.workspace_id, 10, None, &control),
        Err(TopologyError::Cancelled)
    ));
    assert!(matches!(
        db.get_layout_controlled(&workspace.workspace_id, "default", &control),
        Err(TopologyError::Cancelled)
    ));
    assert!(matches!(
        db.workspace_overview(&workspace.workspace_id, &control, |_| {}),
        Err(TopologyError::Cancelled)
    ));

    let expired = Arc::new(AtomicBool::new(false));
    let control =
        TopologyQueryControl::with_deadline(expired, Instant::now() - Duration::from_millis(1));
    assert!(matches!(
        db.topology_snapshot(&workspace.workspace_id, 10, None, 10, &control),
        Err(TopologyError::TimedOut)
    ));
    assert!(matches!(
        db.list_ports_controlled(&workspace.workspace_id, "unknown-asset", 10, None, &control),
        Err(TopologyError::TimedOut)
    ));
}

#[test]
fn overview_counts_are_workspace_local_and_provenance_complete() {
    let db = test_db();
    let default = default_workspace_id(&db);
    let registration = register(&db, "device/overview", None);
    let switch = create_asset(&db, &default, "switch", "Switch");
    let server = create_asset(&db, &default, "server", "Server");
    let link = create_link(&db, &default, &registration.asset_id, &switch.asset_id);

    let conn = db.test_connection();
    {
        let switch_internal: i64 = conn
            .query_row(
                "SELECT id FROM network_assets WHERE asset_id = ?1",
                [switch.asset_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        let server_internal: i64 = conn
            .query_row(
                "SELECT id FROM network_assets WHERE asset_id = ?1",
                [server.asset_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        let default_internal = internal_workspace_id(&conn, &default);
        conn.execute(
            "INSERT INTO topology_links(link_id, workspace_id, source_asset_id,
                 target_asset_id, relation, layer, provenance, first_seen_at_ms,
                 last_seen_at_ms, revision, created_at_ms, updated_at_ms)
             VALUES('observed-overview', ?1, ?2, ?3, 'physical', 'physical',
                    'observed', 1, 2, 0, 1, 1)",
            params![default_internal, switch_internal, server_internal],
        )
        .unwrap();
    }
    drop(conn);

    let other = create_workspace(&db, "Other overview");
    create_asset(&db, &other.workspace_id, "unknown", "Elsewhere");

    let mut devices = Vec::new();
    let overview = db
        .workspace_overview(&default, &Default::default(), |batch| {
            devices.extend(batch.iter().cloned());
        })
        .unwrap();
    assert_eq!(overview.asset_counts.get("router"), Some(&1));
    assert_eq!(overview.asset_counts.get("switch"), Some(&1));
    assert_eq!(overview.asset_counts.get("server"), Some(&1));
    assert_eq!(overview.asset_counts.get("host"), None);
    assert_eq!(overview.unmonitored_asset_count, 2);
    assert_eq!(overview.link_counts.get("manual"), Some(&1));
    assert_eq!(overview.link_counts.get("observed"), Some(&1));
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].device_id, registration.device_id);
    assert_eq!(link.provenance, "manual");

    let mut other_devices = Vec::new();
    let other_overview = db
        .workspace_overview(&other.workspace_id, &Default::default(), |batch| {
            other_devices.extend(batch.iter().cloned());
        })
        .unwrap();
    assert_eq!(other_overview.asset_counts.get("unknown"), Some(&1));
    assert_eq!(other_overview.asset_counts.get("router"), None);
    assert_eq!(other_overview.unmonitored_asset_count, 1);
    assert!(other_devices.is_empty());
}

#[test]
fn overview_of_empty_workspace_visits_no_devices() {
    let db = test_db();
    let workspace = default_workspace_id(&db);
    let mut visited = 0;
    let overview = db
        .workspace_overview(&workspace, &Default::default(), |batch| {
            visited += batch.len();
        })
        .unwrap();
    assert!(overview.asset_counts.is_empty());
    assert_eq!(overview.unmonitored_asset_count, 0);
    assert!(overview.link_counts.is_empty());
    assert_eq!(visited, 0);
}

#[test]
fn overview_streams_twenty_thousand_devices_in_bounded_batches() {
    let db = test_db();
    let workspace = default_workspace_id(&db);
    seed_managed_devices(&db, &workspace, 20_000);

    let mut visited = 0;
    let mut batches = 0;
    let mut peak_batch = 0;
    let overview = db
        .workspace_overview(&workspace, &Default::default(), |batch| {
            batches += 1;
            peak_batch = peak_batch.max(batch.len());
            visited += batch.len();
        })
        .unwrap();

    assert_eq!(visited, 20_000);
    assert_eq!(overview.asset_counts.get("router"), Some(&20_000));
    assert_eq!(overview.unmonitored_asset_count, 0);
    assert_eq!(
        batches,
        20_000usize.div_ceil(WORKSPACE_OVERVIEW_DEVICE_BATCH)
    );
    assert!(
        peak_batch <= WORKSPACE_OVERVIEW_DEVICE_BATCH,
        "peak resident device batch {peak_batch} exceeds {}",
        WORKSPACE_OVERVIEW_DEVICE_BATCH
    );
}

#[test]
fn overview_stops_between_batches_on_cancellation_or_deadline() {
    let db = test_db();
    let workspace = default_workspace_id(&db);
    seed_managed_devices(&db, &workspace, WORKSPACE_OVERVIEW_DEVICE_BATCH * 3);

    let cancelled = Arc::new(AtomicBool::new(false));
    let control = TopologyQueryControl::with_deadline(
        cancelled.clone(),
        Instant::now() + Duration::from_secs(30),
    );
    let mut visits = 0;
    let result = db.workspace_overview(&workspace, &control, |batch| {
        visits += 1;
        assert!(batch.len() <= WORKSPACE_OVERVIEW_DEVICE_BATCH);
        if visits == 1 {
            cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });
    assert!(matches!(result, Err(TopologyError::Cancelled)));
    assert_eq!(
        visits, 1,
        "no readiness work may continue after cancellation"
    );

    let control = TopologyQueryControl::with_deadline(
        Arc::new(AtomicBool::new(false)),
        Instant::now() + Duration::from_millis(20),
    );
    let mut visits = 0;
    let result = db.workspace_overview(&workspace, &control, |_| {
        visits += 1;
        if visits == 1 {
            std::thread::sleep(Duration::from_millis(30));
        }
    });
    assert!(matches!(result, Err(TopologyError::TimedOut)));
    assert_eq!(
        visits, 1,
        "no readiness work may continue after the deadline"
    );
}
