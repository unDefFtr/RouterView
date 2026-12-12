use super::*;

use rusqlite::params;
use serde_json::{json, Value};

const UNKNOWN_ASSET: &str = "33333333-3333-4333-8333-333333333333";

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

async fn start() -> (reqwest::Client, TestSetupServer, TestSession) {
    let client = client();
    let (server, token) = start_setup_server_with_connector(offline_connector()).await;
    let admin = setup_admin(&client, &server, &token).await;
    (client, server, admin)
}

fn default_workspace(server: &TestSetupServer) -> String {
    workspace_id_by_name(server, "Default")
}

async fn create_asset(
    client: &reqwest::Client,
    server: &TestSetupServer,
    admin: &TestSession,
    workspace_id: &str,
    body: Value,
) -> Value {
    let (status, asset) = send_api_json(
        client,
        server,
        admin,
        reqwest::Method::POST,
        &format!("/api/workspaces/{workspace_id}/assets"),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{asset}");
    asset
}

async fn create_port(
    client: &reqwest::Client,
    server: &TestSetupServer,
    admin: &TestSession,
    workspace_id: &str,
    asset_id: &str,
    body: Value,
) -> Value {
    let (status, port) = send_api_json(
        client,
        server,
        admin,
        reqwest::Method::POST,
        &format!("/api/workspaces/{workspace_id}/assets/{asset_id}/ports"),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{port}");
    port
}

async fn create_link(
    client: &reqwest::Client,
    server: &TestSetupServer,
    admin: &TestSession,
    workspace_id: &str,
    body: Value,
) -> Value {
    let (status, link) = send_api_json(
        client,
        server,
        admin,
        reqwest::Method::POST,
        &format!("/api/workspaces/{workspace_id}/links"),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{link}");
    link
}

fn asset_ids(page: &Value) -> Vec<String> {
    page["assets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|asset| asset["asset_id"].as_str().unwrap().to_string())
        .collect()
}

fn error_code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or_default()
}

fn internal_workspace(conn: &rusqlite::Connection, public_id: &str) -> i64 {
    conn.query_row(
        "SELECT id FROM workspaces WHERE workspace_id = ?1",
        [public_id],
        |row| row.get(0),
    )
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn topology_routes_enforce_authentication_origin_csrf_and_roles() {
    let (client, server, admin) = start().await;
    let workspace_id = default_workspace(&server);
    let asset_path = format!("/api/workspaces/{workspace_id}/assets");
    let layout_path = format!("/api/workspaces/{workspace_id}/layout");
    let topology_path = format!("/api/workspaces/{workspace_id}/topology");
    let overview_path = format!("/api/workspaces/{workspace_id}/overview");

    for (method, path) in [
        (reqwest::Method::GET, asset_path.as_str()),
        (reqwest::Method::POST, asset_path.as_str()),
        (reqwest::Method::GET, topology_path.as_str()),
        (reqwest::Method::GET, layout_path.as_str()),
        (reqwest::Method::PUT, layout_path.as_str()),
        (reqwest::Method::GET, overview_path.as_str()),
    ] {
        let response = client
            .request(method, format!("{}{path}", server.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }

    let missing_csrf = authed(&client, &server, &admin, reqwest::Method::POST, &asset_path)
        .json(&json!({"kind": "switch", "name": "Core"}))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_csrf.status(), StatusCode::FORBIDDEN);

    let foreign_origin = client
        .post(format!("{}{asset_path}", server.base_url))
        .header(header::COOKIE, &admin.cookie)
        .header("x-csrf-token", &admin.csrf)
        .header(header::ORIGIN, "https://evil.example")
        .json(&json!({"kind": "switch", "name": "Core"}))
        .send()
        .await
        .unwrap();
    assert_eq!(foreign_origin.status(), StatusCode::FORBIDDEN);

    let viewer = viewer_session(&client, &server, &admin).await;
    for path in [
        asset_path.as_str(),
        topology_path.as_str(),
        layout_path.as_str(),
    ] {
        let (status, _) = get_json(&client, &server, &viewer, path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
    }
    for (method, path, body) in [
        (
            reqwest::Method::POST,
            asset_path.as_str(),
            json!({"kind": "switch", "name": "Viewer switch"}),
        ),
        (
            reqwest::Method::PUT,
            layout_path.as_str(),
            json!({
                "expected_revision": 0,
                "viewport": {"x": 0, "y": 0, "zoom": 1},
                "positions": []
            }),
        ),
    ] {
        let (status, response) = send_api_json(&client, &server, &viewer, method, path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{response}");
        assert_eq!(error_code(&response), "forbidden");
    }
    let viewer_asset = create_asset(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({"kind": "switch", "name": "Admin switch"}),
    )
    .await;
    let (status, response) = send_api_json(
        &client,
        &server,
        &viewer,
        reqwest::Method::PUT,
        &format!(
            "/api/workspaces/{workspace_id}/assets/{}",
            viewer_asset["asset_id"].as_str().unwrap()
        ),
        json!({"name": "Changed", "expected_revision": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(error_code(&response), "forbidden");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn asset_crud_enforces_contracts_scope_and_revisions() {
    let (client, server, admin) = start().await;
    let workspace_id = default_workspace(&server);
    let base = format!("/api/workspaces/{workspace_id}/assets");

    let (status, page) = get_json(&client, &server, &admin, &base).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["assets"], json!([]));
    assert_eq!(page["total"], 0);
    assert_eq!(
        page["page"],
        json!({"limit": 500, "cursor": null, "next_cursor": null, "has_more": false})
    );

    let asset = create_asset(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({
            "kind": "switch",
            "name": "  Core switch  ",
            "description": "dc1",
            "vendor": "Ubiquiti",
            "model": "USW-24",
            "serial": "SN-1",
            "management_address": "192.0.2.10"
        }),
    )
    .await;
    let asset_id = asset["asset_id"].as_str().unwrap().to_string();
    assert_eq!(asset["workspace_id"], workspace_id);
    assert_eq!(asset["kind"], "switch");
    assert_eq!(asset["name"], "Core switch");
    assert_eq!(asset["description"], "dc1");
    assert_eq!(asset["managed"], false);
    assert!(asset["device_id"].is_null());
    assert_eq!(asset["revision"], 0);
    assert!(asset["created_at_ms"].is_number());
    assert!(asset["updated_at_ms"].is_number());

    let (status, fetched) = get_json(&client, &server, &admin, &format!("{base}/{asset_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["asset_id"], asset_id);

    let (status, updated) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("{base}/{asset_id}"),
        json!({
            "name": "Core switch 2",
            "description": null,
            "vendor": null,
            "expected_revision": 0
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["name"], "Core switch 2");
    assert!(updated["description"].is_null());
    assert!(updated["vendor"].is_null());
    assert_eq!(updated["model"], "USW-24");
    assert_eq!(updated["revision"], 1);

    let (status, conflict) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("{base}/{asset_id}"),
        json!({"name": "Stale", "expected_revision": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&conflict), "revision_conflict");

    for body in [
        json!({"kind": "bridge", "name": "Bad kind"}),
        json!({"kind": "switch", "name": ""}),
        json!({"kind": "switch", "name": "x".repeat(129)}),
        json!({"kind": "switch", "name": "Bad description", "description": "x".repeat(501)}),
        json!({"kind": "switch", "name": "Bad vendor", "vendor": "x".repeat(129)}),
        json!({"kind": "switch", "name": "Bad address", "management_address": "x".repeat(254)}),
    ] {
        let (status, response) =
            send_api_json(&client, &server, &admin, reqwest::Method::POST, &base, body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
        assert_eq!(error_code(&response), "invalid_data");
    }

    // Server-generated ids and unknown fields are rejected before any write.
    let (status, response) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::POST,
        &base,
        json!({"kind": "switch", "name": "Spoof", "asset_id": asset_id}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error_code(&response), "invalid_json");

    // The global body limit rejects an oversized mutation before validation.
    let oversized = "x".repeat(3 * 1024 * 1024);
    let (status, _) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::POST,
        &base,
        json!({"kind": "switch", "name": oversized}),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

    let (status, response) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("{base}/{asset_id}"),
        json!({"name": null, "expected_revision": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error_code(&response), "invalid_data");

    let (status, _) = get_json(&client, &server, &admin, &format!("{base}/{UNKNOWN_ASSET}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, response) =
        get_json(&client, &server, &admin, &format!("{base}/not-a-uuid")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&response), "invalid_path");

    let malformed = client
        .get(format!(
            "{}/api/workspaces/not-a-uuid/assets",
            server.base_url
        ))
        .header(header::COOKIE, &admin.cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);

    let other = create_workspace(&client, &server, &admin, "Other assets").await;
    let other_id = other["workspace_id"].as_str().unwrap();
    for (method, path) in [
        (
            reqwest::Method::GET,
            format!("/api/workspaces/{other_id}/assets/{asset_id}"),
        ),
        (
            reqwest::Method::PUT,
            format!("/api/workspaces/{other_id}/assets/{asset_id}"),
        ),
        (
            reqwest::Method::DELETE,
            format!("/api/workspaces/{other_id}/assets/{asset_id}?expected_revision=1"),
        ),
    ] {
        let (status, response) = if method == reqwest::Method::GET {
            get_json(&client, &server, &admin, &path).await
        } else if method == reqwest::Method::PUT {
            send_api_json(
                &client,
                &server,
                &admin,
                method,
                &path,
                json!({"name": "Cross", "expected_revision": 1}),
            )
            .await
        } else {
            send_without_body(&client, &server, &admin, method, &path).await
        };
        assert_eq!(status, StatusCode::NOT_FOUND, "{path} {response}");
        assert_eq!(error_code(&response), "not_found");
    }

    // Pagination is ordered by public id and does not repeat entries.
    let mut expected = vec![asset_id.clone()];
    for name in ["Asset A", "Asset B", "Asset C"] {
        let created = create_asset(
            &client,
            &server,
            &admin,
            &workspace_id,
            json!({"kind": "host", "name": name}),
        )
        .await;
        expected.push(created["asset_id"].as_str().unwrap().to_string());
    }
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..4 {
        let mut path = format!("{base}?limit=2");
        if let Some(cursor) = &cursor {
            path.push_str(&format!("&cursor={cursor}"));
        }
        let (status, page) = get_json(&client, &server, &admin, &path).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page["total"], 4);
        seen.extend(asset_ids(&page));
        cursor = page["page"]["next_cursor"].as_str().map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    seen.sort();
    expected.sort();
    assert_eq!(
        seen, expected,
        "cursor traversal must visit each asset once"
    );
    assert_eq!(cursor, None);

    let (status, response) = get_json(&client, &server, &admin, &format!("{base}?limit=501")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error_code(&response), "invalid_data");
    let (status, response) = get_json(&client, &server, &admin, &format!("{base}?limit=x")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&response), "invalid_query");
    let (status, response) =
        get_json(&client, &server, &admin, &format!("{base}?cursor=wm1:YWJj")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error_code(&response), "invalid_data");

    let (status, _) = send_without_body(
        &client,
        &server,
        &admin,
        reqwest::Method::DELETE,
        &format!("{base}/{asset_id}?expected_revision=0"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = send_without_body(
        &client,
        &server,
        &admin,
        reqwest::Method::DELETE,
        &format!("{base}/{asset_id}?expected_revision=1"),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = get_json(&client, &server, &admin, &format!("{base}/{asset_id}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, response) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("{base}/{asset_id}"),
        json!({"name": "Deleted", "expected_revision": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error_code(&response), "not_found");

    let device = register(&client, &server, &admin, "192.0.2.60").await;
    let managed_asset = device["asset_id"].as_str().unwrap().to_string();
    assert_eq!(device["workspace_id"], workspace_id);
    let (status, response) = send_without_body(
        &client,
        &server,
        &admin,
        reqwest::Method::DELETE,
        &format!("{base}/{managed_asset}?expected_revision=0"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&response), "managed_asset_immutable");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manual_admission_limits_map_to_conflict_codes() {
    let (client, server, admin) = start().await;
    let workspace_id = default_workspace(&server);
    {
        let conn = server.state.traffic_db.test_connection();
        let workspace_internal = internal_workspace(&conn, &workspace_id);
        conn.execute_batch("BEGIN").unwrap();
        {
            let mut assets = conn
                .prepare(
                    "INSERT INTO network_assets(asset_id, router_id, workspace_id, kind, name,
                         revision, created_at_ms, updated_at_ms)
                     VALUES(?1, NULL, ?2, 'switch', ?3, 0, 1, 1)",
                )
                .unwrap();
            for index in 0..500 {
                assets
                    .execute(params![
                        format!("00000000-0000-4000-8000-{index:012}"),
                        workspace_internal,
                        format!("admitted {index}")
                    ])
                    .unwrap();
            }
        }
        conn.execute_batch("COMMIT").unwrap();
    }
    let (status, response) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::POST,
        &format!("/api/workspaces/{workspace_id}/assets"),
        json!({"kind": "switch", "name": "Overflow"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&response), "asset_limit_reached");

    let (_, page) = get_json(
        &client,
        &server,
        &admin,
        &format!("/api/workspaces/{workspace_id}/assets?limit=1"),
    )
    .await;
    let asset_id = page["assets"][0]["asset_id"].as_str().unwrap().to_string();
    {
        let conn = server.state.traffic_db.test_connection();
        let asset_internal: i64 = conn
            .query_row(
                "SELECT id FROM network_assets WHERE asset_id = ?1",
                [asset_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute_batch("BEGIN").unwrap();
        {
            let mut ports = conn
                .prepare(
                    "INSERT INTO asset_ports(port_id, asset_id, interface_id, label, medium,
                         notes, revision, created_at_ms, updated_at_ms)
                     VALUES(?1, ?2, NULL, ?3, 'unknown', NULL, 0, 1, 1)",
                )
                .unwrap();
            for index in 0..256 {
                ports
                    .execute(params![
                        format!("admitted-port-{index:03}"),
                        asset_internal,
                        format!("port {index}")
                    ])
                    .unwrap();
            }
        }
        conn.execute_batch("COMMIT").unwrap();
    }
    let (status, response) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::POST,
        &format!("/api/workspaces/{workspace_id}/assets/{asset_id}/ports"),
        json!({"label": "Overflow port"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&response), "port_limit_reached");

    let other_asset = {
        let (_, other_page) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{workspace_id}/assets?limit=2"),
        )
        .await;
        let assets = asset_ids(&other_page);
        assets
            .into_iter()
            .find(|candidate| candidate != &asset_id)
            .unwrap()
    };
    {
        let conn = server.state.traffic_db.test_connection();
        let workspace_internal = internal_workspace(&conn, &workspace_id);
        let source: i64 = conn
            .query_row(
                "SELECT id FROM network_assets WHERE asset_id = ?1",
                [asset_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        let target: i64 = conn
            .query_row(
                "SELECT id FROM network_assets WHERE asset_id = ?1",
                [other_asset.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute_batch("BEGIN").unwrap();
        {
            let mut links = conn
                .prepare(
                    "INSERT INTO topology_links(link_id, workspace_id, source_asset_id,
                         target_asset_id, relation, layer, provenance, revision,
                         created_at_ms, updated_at_ms)
                     VALUES(?1, ?2, ?3, ?4, 'physical', 'physical', 'manual', 0, 1, 1)",
                )
                .unwrap();
            for index in 0..2000 {
                links
                    .execute(params![
                        format!("admitted-link-{index:04}"),
                        workspace_internal,
                        source,
                        target
                    ])
                    .unwrap();
            }
        }
        conn.execute_batch("COMMIT").unwrap();
    }
    let (status, response) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::POST,
        &format!("/api/workspaces/{workspace_id}/links"),
        json!({
            "source": {"asset_id": asset_id},
            "target": {"asset_id": other_asset},
            "relation": "physical"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&response), "link_limit_reached");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn port_crud_observes_ownership_revisions_and_observed_immutability() {
    let (client, server, admin) = start().await;
    let workspace_id = default_workspace(&server);
    let asset = create_asset(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({"kind": "switch", "name": "Ports"}),
    )
    .await;
    let asset_id = asset["asset_id"].as_str().unwrap().to_string();
    let base = format!("/api/workspaces/{workspace_id}/assets/{asset_id}/ports");

    let port = create_port(
        &client,
        &server,
        &admin,
        &workspace_id,
        &asset_id,
        json!({"label": "Port 1"}),
    )
    .await;
    let port_id = port["port_id"].as_str().unwrap().to_string();
    assert_eq!(port["medium"], "unknown");
    assert_eq!(port["observed"], false);
    assert_eq!(port["active"], true);
    assert!(port["interface_key"].is_null());
    assert_eq!(port["revision"], 0);

    let copper = create_port(
        &client,
        &server,
        &admin,
        &workspace_id,
        &asset_id,
        json!({"label": "Port 2", "medium": "copper", "notes": "uplink"}),
    )
    .await;
    assert_eq!(copper["medium"], "copper");

    let (status, response) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::POST,
        &base,
        json!({"label": "Null medium", "medium": null}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error_code(&response), "invalid_data");

    let (status, first_page) = get_json(&client, &server, &admin, &format!("{base}?limit=1")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first_page["total"], 2);
    assert_eq!(first_page["ports"].as_array().unwrap().len(), 1);
    assert_eq!(first_page["page"]["has_more"], true);
    let cursor = first_page["page"]["next_cursor"].as_str().unwrap();
    let (status, second_page) = get_json(
        &client,
        &server,
        &admin,
        &format!("{base}?limit=1&cursor={cursor}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second_page["ports"].as_array().unwrap().len(), 1);
    assert_eq!(second_page["page"]["has_more"], false);
    let mut traversed = vec![
        first_page["ports"][0]["port_id"]
            .as_str()
            .unwrap()
            .to_string(),
        second_page["ports"][0]["port_id"]
            .as_str()
            .unwrap()
            .to_string(),
    ];
    traversed.sort();
    let mut expected_ports = vec![
        port_id.clone(),
        copper["port_id"].as_str().unwrap().to_string(),
    ];
    expected_ports.sort();
    assert_eq!(
        traversed, expected_ports,
        "cursor traversal must visit each port once"
    );

    let (status, updated) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("{base}/{port_id}"),
        json!({"label": "Port one", "notes": null, "expected_revision": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["label"], "Port one");
    assert!(updated["notes"].is_null());
    assert_eq!(updated["medium"], "unknown");
    assert_eq!(updated["revision"], 1);

    let (status, conflict) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("{base}/{port_id}"),
        json!({"label": "Stale", "expected_revision": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&conflict), "revision_conflict");

    let other_asset = create_asset(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({"kind": "switch", "name": "Other ports"}),
    )
    .await;
    let other_asset_id = other_asset["asset_id"].as_str().unwrap();
    let (status, _) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("/api/workspaces/{workspace_id}/assets/{other_asset_id}/ports/{port_id}"),
        json!({"label": "Moved", "expected_revision": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Observed ports are projected by polling and are read-only here.
    let device = register(&client, &server, &admin, "192.0.2.61").await;
    let managed_asset = device["asset_id"].as_str().unwrap().to_string();
    let observed_port = uuid::Uuid::new_v4().to_string();
    {
        let conn = server.state.traffic_db.test_connection();
        let router_id: i64 = conn
            .query_row(
                "SELECT id FROM routers WHERE internal_uuid = ?1",
                [device["device_id"].as_str().unwrap()],
                |row| row.get(0),
            )
            .unwrap();
        let asset_internal: i64 = conn
            .query_row(
                "SELECT id FROM network_assets WHERE asset_id = ?1",
                [managed_asset.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO router_interfaces(id, router_id, interface_key, name, kind,
                 first_seen_at_ms, last_seen_at_ms)
             VALUES(900001, ?1, 'routeros:*1', 'ether1', 'wan', 1, 2)",
            [router_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO asset_ports(port_id, asset_id, interface_id, label, medium, notes,
                 revision, created_at_ms, updated_at_ms)
             VALUES(?1, ?2, 900001, 'ether1', 'unknown', NULL, 0, 1, 1)",
            params![observed_port, asset_internal],
        )
        .unwrap();
    }
    let observed_base = format!("/api/workspaces/{workspace_id}/assets/{managed_asset}/ports");
    let (status, observed_page) = get_json(&client, &server, &admin, &observed_base).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(observed_page["total"], 1);
    assert_eq!(observed_page["ports"][0]["observed"], true);
    assert_eq!(observed_page["ports"][0]["active"], true);
    assert_eq!(observed_page["ports"][0]["interface_key"], "routeros:*1");

    let (status, response) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("{observed_base}/{observed_port}"),
        json!({"label": "Renamed", "expected_revision": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&response), "observed_port_immutable");
    let (status, _) = send_without_body(
        &client,
        &server,
        &admin,
        reqwest::Method::DELETE,
        &format!("{observed_base}/{observed_port}?expected_revision=0"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Manual ports are allowed on managed assets.
    let manual = create_port(
        &client,
        &server,
        &admin,
        &workspace_id,
        &managed_asset,
        json!({"label": "Manual uplink", "medium": "fiber"}),
    )
    .await;
    assert_eq!(manual["observed"], false);

    let (status, _) = send_without_body(
        &client,
        &server,
        &admin,
        reqwest::Method::DELETE,
        &format!("{base}/{port_id}?expected_revision=0"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = send_without_body(
        &client,
        &server,
        &admin,
        reqwest::Method::DELETE,
        &format!("{base}/{port_id}?expected_revision=1"),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn link_crud_enforces_provenance_endpoints_and_revisions() {
    let (client, server, admin) = start().await;
    let workspace_id = default_workspace(&server);
    let base = format!("/api/workspaces/{workspace_id}/links");
    let source = create_asset(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({"kind": "switch", "name": "Source"}),
    )
    .await;
    let target = create_asset(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({"kind": "switch", "name": "Target"}),
    )
    .await;
    let source_id = source["asset_id"].as_str().unwrap().to_string();
    let target_id = target["asset_id"].as_str().unwrap().to_string();
    let source_port = create_port(
        &client,
        &server,
        &admin,
        &workspace_id,
        &source_id,
        json!({"label": "sfp1", "medium": "fiber"}),
    )
    .await;
    let target_port = create_port(
        &client,
        &server,
        &admin,
        &workspace_id,
        &target_id,
        json!({"label": "sfp2", "medium": "fiber"}),
    )
    .await;

    let link = create_link(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({
            "source": {"asset_id": source_id, "port_id": source_port["port_id"]},
            "target": {"asset_id": target_id, "port_id": target_port["port_id"]},
            "relation": "physical",
            "label": "uplink",
            "notes": "declared"
        }),
    )
    .await;
    let link_id = link["link_id"].as_str().unwrap().to_string();
    assert_eq!(link["workspace_id"], workspace_id);
    assert_eq!(link["layer"], "physical");
    assert_eq!(link["provenance"], "manual");
    assert!(link["confidence"].is_null());
    assert!(link["evidence"].is_null());
    assert!(link["first_seen_at_ms"].is_null());
    assert!(link["last_seen_at_ms"].is_null());
    assert_eq!(link["source"]["asset_id"], source_id);
    assert_eq!(link["target"]["asset_id"], target_id);
    assert_eq!(link["revision"], 0);

    for body in [
        json!({
            "source": {"asset_id": source_id},
            "target": {"asset_id": target_id},
            "relation": "physical",
            "provenance": "manual"
        }),
        json!({
            "source": {"asset_id": source_id},
            "target": {"asset_id": target_id},
            "relation": "physical",
            "confidence": 0.5
        }),
        json!({
            "source": {"asset_id": source_id},
            "target": {"asset_id": target_id},
            "relation": "physical",
            "evidence": "ll"
        }),
        json!({
            "source": {"asset_id": source_id},
            "target": {"asset_id": target_id},
            "relation": "physical",
            "first_seen_at_ms": 1
        }),
        json!({"source": {"asset_id": source_id}, "target": {"asset_id": source_id}, "relation": "physical"}),
        json!({
            "source": {"asset_id": source_id, "port_id": target_port["port_id"]},
            "target": {"asset_id": target_id},
            "relation": "physical"
        }),
        json!({
            "source": {"asset_id": source_id},
            "target": {"asset_id": target_id},
            "relation": "bridge"
        }),
        json!({
            "source": {"asset_id": source_id},
            "target": {"asset_id": target_id},
            "relation": "physical",
            "layer": null
        }),
    ] {
        let (status, response) =
            send_api_json(&client, &server, &admin, reqwest::Method::POST, &base, body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
        assert_eq!(error_code(&response), "invalid_data");
    }

    let other = create_workspace(&client, &server, &admin, "Link elsewhere").await;
    let other_asset = create_asset(
        &client,
        &server,
        &admin,
        other["workspace_id"].as_str().unwrap(),
        json!({"kind": "switch", "name": "Elsewhere"}),
    )
    .await;
    let (status, response) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::POST,
        &base,
        json!({
            "source": {"asset_id": source_id},
            "target": {"asset_id": other_asset["asset_id"]},
            "relation": "physical"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error_code(&response), "not_found");

    let (status, updated) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("{base}/{link_id}"),
        json!({"label": "changed", "expected_revision": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["label"], "changed");
    assert_eq!(updated["notes"], "declared");
    assert_eq!(updated["relation"], "physical");
    assert_eq!(updated["source"]["port_id"], source_port["port_id"]);
    assert_eq!(updated["revision"], 1);

    let (status, updated) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("{base}/{link_id}"),
        json!({"relation": "wireless", "layer": "logical", "expected_revision": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["relation"], "wireless");
    assert_eq!(updated["layer"], "logical");
    assert_eq!(updated["revision"], 2);

    let (status, conflict) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("{base}/{link_id}"),
        json!({"label": "stale", "expected_revision": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&conflict), "revision_conflict");

    for body in [
        json!({"provenance": "manual", "expected_revision": 2}),
        json!({"relation": null, "expected_revision": 2}),
        json!({"source": null, "expected_revision": 2}),
    ] {
        let (status, response) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &format!("{base}/{link_id}"),
            body,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
        assert_eq!(error_code(&response), "invalid_data");
    }

    // A non-manual link is reserved for discovery ingestion and is not editable.
    let observed_id = uuid::Uuid::new_v4().to_string();
    {
        let conn = server.state.traffic_db.test_connection();
        let workspace_internal = internal_workspace(&conn, &workspace_id);
        let source_internal: i64 = conn
            .query_row(
                "SELECT id FROM network_assets WHERE asset_id = ?1",
                [source_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        let target_internal: i64 = conn
            .query_row(
                "SELECT id FROM network_assets WHERE asset_id = ?1",
                [target_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO topology_links(link_id, workspace_id, source_asset_id,
                 target_asset_id, relation, layer, provenance, first_seen_at_ms,
                 last_seen_at_ms, revision, created_at_ms, updated_at_ms)
             VALUES(?1, ?2, ?3, ?4, 'physical', 'physical', 'observed', 1, 2, 0, 1, 1)",
            params![
                observed_id,
                workspace_internal,
                source_internal,
                target_internal
            ],
        )
        .unwrap();
    }
    let (status, response) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("{base}/{observed_id}"),
        json!({"label": "nope", "expected_revision": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&response), "conflict");

    let (status, _) = send_without_body(
        &client,
        &server,
        &admin,
        reqwest::Method::DELETE,
        &format!("{base}/{link_id}?expected_revision=1"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = send_without_body(
        &client,
        &server,
        &admin,
        reqwest::Method::DELETE,
        &format!("{base}/{link_id}?expected_revision=2"),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, overview) = get_json(
        &client,
        &server,
        &admin,
        &format!("/api/workspaces/{workspace_id}/overview"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(overview["link_counts"]["manual"], 0);
    assert_eq!(overview["link_counts"]["observed"], 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn layout_save_is_atomic_bounded_and_revision_checked() {
    let (client, server, admin) = start().await;
    let workspace_id = default_workspace(&server);
    let base = format!("/api/workspaces/{workspace_id}/layout");
    let a = create_asset(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({"kind": "switch", "name": "A"}),
    )
    .await;
    let b = create_asset(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({"kind": "switch", "name": "B"}),
    )
    .await;
    let c = create_asset(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({"kind": "switch", "name": "C"}),
    )
    .await;
    let (a, b, c) = (
        a["asset_id"].as_str().unwrap().to_string(),
        b["asset_id"].as_str().unwrap().to_string(),
        c["asset_id"].as_str().unwrap().to_string(),
    );

    let (status, initial) = get_json(&client, &server, &admin, &base).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(initial["revision"], 0);
    assert_eq!(
        initial["viewport"],
        json!({"x": 0.0, "y": 0.0, "zoom": 1.0})
    );
    assert_eq!(initial["positions"], json!([]));
    assert_eq!(initial["stored_count"], 0);
    assert_eq!(initial["asset_count"], 3);
    assert_eq!(initial["complete"], false);

    let full = json!([
        {"asset_id": a, "x": 10.0, "y": 20.0},
        {"asset_id": b, "x": 30.0, "y": 40.0},
        {"asset_id": c, "x": 50.0, "y": 60.0}
    ]);
    for body in [
        json!({
            "expected_revision": 0,
            "viewport": {"x": 0.0, "y": 0.0, "zoom": 1.0},
            "positions": [
                {"asset_id": a, "x": 1.0, "y": 1.0},
                {"asset_id": a, "x": 2.0, "y": 2.0}
            ]
        }),
        json!({
            "expected_revision": 0,
            "viewport": {"x": 0.0, "y": 0.0, "zoom": 1.0},
            "positions": [
                {"asset_id": a, "x": 1.0, "y": 1.0},
                {"asset_id": UNKNOWN_ASSET, "x": 2.0, "y": 2.0}
            ]
        }),
        json!({
            "expected_revision": 0,
            "viewport": {"x": 0.0, "y": 0.0, "zoom": 1.0},
            "positions": [{"asset_id": a, "x": 10_000_001.0, "y": 0.0}]
        }),
        json!({
            "expected_revision": 0,
            "viewport": {"x": 0.0, "y": 0.0, "zoom": 0.05},
            "positions": []
        }),
    ] {
        let (status, response) =
            send_api_json(&client, &server, &admin, reqwest::Method::PUT, &base, body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
        assert_eq!(error_code(&response), "invalid_data");
    }
    // `positions` is required and non-null; a missing field is a shape error.
    let (status, response) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &base,
        json!({"expected_revision": 0, "viewport": {"x": 0.0, "y": 0.0, "zoom": 1.0}}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error_code(&response), "invalid_json");
    // No rejected request changed the stored layout.
    let (status, unchanged) = get_json(&client, &server, &admin, &base).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(unchanged["revision"], 0);
    assert_eq!(unchanged["positions"], json!([]));

    let (status, response) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &base,
        json!({
            "expected_revision": 9,
            "viewport": {"x": 0.0, "y": 0.0, "zoom": 1.0},
            "positions": []
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&response), "revision_conflict");

    let (status, saved) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &base,
        json!({
            "expected_revision": 0,
            "viewport": {"x": 5.0, "y": 6.0, "zoom": 1.5},
            "positions": full
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["revision"], 1);
    assert_eq!(saved["stored_count"], 3);
    assert_eq!(saved["asset_count"], 3);
    assert_eq!(saved["complete"], true);
    assert_eq!(saved["viewport"]["zoom"], 1.5);
    assert_eq!(saved["positions"].as_array().unwrap().len(), 3);

    let (status, untouched_asset) = get_json(
        &client,
        &server,
        &admin,
        &format!("/api/workspaces/{workspace_id}/assets/{a}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(untouched_asset["revision"], 0);
    assert_eq!(untouched_asset["name"], "A");

    // Replace with two positions: the omitted asset becomes unplaced.
    let (status, partial) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &base,
        json!({
            "expected_revision": 1,
            "viewport": {"x": 0.0, "y": 0.0, "zoom": 1.0},
            "positions": [
                {"asset_id": a, "x": 1.0, "y": 1.0},
                {"asset_id": b, "x": 2.0, "y": 2.0}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(partial["revision"], 2);
    assert_eq!(partial["stored_count"], 2);
    assert_eq!(partial["complete"], false);

    let (status, _) = send_without_body(
        &client,
        &server,
        &admin,
        reqwest::Method::DELETE,
        &format!("/api/workspaces/{workspace_id}/assets/{c}?expected_revision=0"),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, after_delete) = get_json(&client, &server, &admin, &base).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after_delete["asset_count"], 2);
    assert_eq!(after_delete["stored_count"], 2);
    assert_eq!(after_delete["complete"], true);

    // Over-capacity workspaces refuse layout writes instead of truncating them.
    let oversized = create_workspace(&client, &server, &admin, "Oversized").await;
    let oversized_id = oversized["workspace_id"].as_str().unwrap();
    {
        let conn = server.state.traffic_db.test_connection();
        let workspace_internal = internal_workspace(&conn, oversized_id);
        conn.execute_batch("BEGIN").unwrap();
        {
            let mut statement = conn
                .prepare(
                    "INSERT INTO network_assets(asset_id, router_id, workspace_id, kind, name,
                         revision, created_at_ms, updated_at_ms)
                     VALUES(?1, NULL, ?2, 'host', ?3, 0, 1, 1)",
                )
                .unwrap();
            for index in 0..501 {
                statement
                    .execute(params![
                        format!("oversized-{index:03}"),
                        workspace_internal,
                        format!("host {index}")
                    ])
                    .unwrap();
            }
        }
        conn.execute_batch("COMMIT").unwrap();
    }
    let (status, response) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("/api/workspaces/{oversized_id}/layout"),
        json!({
            "expected_revision": 0,
            "viewport": {"x": 0.0, "y": 0.0, "zoom": 1.0},
            "positions": []
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&response), "layout_capacity_exceeded");
    assert!(response["error"]["message"]
        .as_str()
        .unwrap()
        .contains("501"));
    let (status, layout) = get_json(
        &client,
        &server,
        &admin,
        &format!("/api/workspaces/{oversized_id}/layout"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(layout["revision"], 0);
    assert_eq!(layout["asset_count"], 501);
    assert_eq!(layout["complete"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn snapshot_paginates_links_and_reports_only_what_it_returns() {
    let (client, server, admin) = start().await;
    let workspace_id = default_workspace(&server);
    let base = format!("/api/workspaces/{workspace_id}/topology");
    let a = create_asset(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({"kind": "switch", "name": "A"}),
    )
    .await;
    let b = create_asset(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({"kind": "switch", "name": "B"}),
    )
    .await;
    let c = create_asset(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({"kind": "switch", "name": "C"}),
    )
    .await;
    let (a, b, c) = (
        a["asset_id"].as_str().unwrap().to_string(),
        b["asset_id"].as_str().unwrap().to_string(),
        c["asset_id"].as_str().unwrap().to_string(),
    );
    create_link(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({"source": {"asset_id": a}, "target": {"asset_id": b}, "relation": "physical"}),
    )
    .await;
    create_link(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({"source": {"asset_id": b}, "target": {"asset_id": c}, "relation": "physical"}),
    )
    .await;
    let _ = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("/api/workspaces/{workspace_id}/layout"),
        json!({
            "expected_revision": 0,
            "viewport": {"x": 1.0, "y": 2.0, "zoom": 1.25},
            "positions": [
                {"asset_id": a, "x": 10.0, "y": 20.0},
                {"asset_id": b, "x": 30.0, "y": 40.0},
                {"asset_id": c, "x": 50.0, "y": 60.0}
            ]
        }),
    )
    .await;

    let (status, snapshot) = get_json(&client, &server, &admin, &base).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(snapshot["workspace_id"], workspace_id);
    assert_eq!(
        snapshot["totals"],
        json!({"asset_count": 3, "link_count": 2})
    );
    assert_eq!(snapshot["assets"].as_array().unwrap().len(), 3);
    assert_eq!(snapshot["links"].as_array().unwrap().len(), 2);
    assert_eq!(snapshot["asset_refs"], json!([]));
    assert_eq!(snapshot["links_complete"], true);
    assert_eq!(snapshot["graph_complete"], true);
    assert_eq!(snapshot["page"]["limit"], 500);
    assert_eq!(snapshot["page"]["has_more"], false);
    assert_eq!(snapshot["layout"]["revision"], 1);
    assert_eq!(snapshot["layout"]["stored_count"], 3);
    assert_eq!(snapshot["layout"]["asset_count"], 3);
    assert_eq!(snapshot["layout"]["complete"], true);
    assert_eq!(snapshot["layout"]["positions"].as_array().unwrap().len(), 3);

    let (status, first_page) = get_json(&client, &server, &admin, &format!("{base}?limit=2")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first_page["assets"].as_array().unwrap().len(), 2);
    assert_eq!(first_page["totals"]["asset_count"], 3);
    assert_eq!(first_page["page"]["has_more"], true);
    assert_eq!(first_page["graph_complete"], false);
    assert_eq!(first_page["links_complete"], true);
    assert!(first_page["page"]["next_cursor"].is_string());
    let page_assets = asset_ids(&first_page);
    assert_eq!(
        first_page["layout"]["positions"].as_array().unwrap().len(),
        2
    );
    for link in first_page["links"].as_array().unwrap() {
        let source = link["source"]["asset_id"].as_str().unwrap();
        let target = link["target"]["asset_id"].as_str().unwrap();
        assert!(
            page_assets.iter().any(|asset| asset == source)
                || page_assets.iter().any(|asset| asset == target)
        );
        for endpoint in [source, target] {
            assert!(
                page_assets.iter().any(|asset| asset == endpoint)
                    || first_page["asset_refs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|reference| reference["asset_id"] == endpoint),
                "endpoint {endpoint} is neither returned nor referenced"
            );
        }
    }

    let cursor = first_page["page"]["next_cursor"].as_str().unwrap();
    let (status, second_page) = get_json(
        &client,
        &server,
        &admin,
        &format!("{base}?limit=2&cursor={cursor}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second_page["assets"].as_array().unwrap().len(), 1);
    assert_eq!(second_page["page"]["has_more"], false);
    assert_eq!(second_page["graph_complete"], false);
    assert!(second_page["page"]["next_cursor"].is_null());

    let (status, truncated) =
        get_json(&client, &server, &admin, &format!("{base}?link_limit=1")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(truncated["links"].as_array().unwrap().len(), 1);
    assert_eq!(truncated["links_complete"], false);
    assert_eq!(truncated["graph_complete"], false);
    assert_eq!(truncated["totals"]["link_count"], 2);

    for query in ["limit=0", "limit=501", "link_limit=0", "link_limit=2001"] {
        let (status, response) =
            get_json(&client, &server, &admin, &format!("{base}?{query}")).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{query}");
        assert_eq!(error_code(&response), "invalid_data");
    }
    let (status, response) = get_json(&client, &server, &admin, &format!("{base}?limit=x")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&response), "invalid_query");
    let (status, response) =
        get_json(&client, &server, &admin, &format!("{base}?cursor=wp1:YWJj")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error_code(&response), "invalid_data");
    let (status, _) = get_json(
        &client,
        &server,
        &admin,
        &format!("/api/workspaces/{UNKNOWN_WORKSPACE}/topology"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // More than one page of assets can never claim a complete graph.
    let large = create_workspace(&client, &server, &admin, "Large graph").await;
    let large_id = large["workspace_id"].as_str().unwrap();
    {
        let conn = server.state.traffic_db.test_connection();
        let workspace_internal = internal_workspace(&conn, large_id);
        conn.execute_batch("BEGIN").unwrap();
        {
            let mut statement = conn
                .prepare(
                    "INSERT INTO network_assets(asset_id, router_id, workspace_id, kind, name,
                         revision, created_at_ms, updated_at_ms)
                     VALUES(?1, NULL, ?2, 'host', ?3, 0, 1, 1)",
                )
                .unwrap();
            for index in 0..501 {
                statement
                    .execute(params![
                        format!("large-{index:03}"),
                        workspace_internal,
                        format!("large host {index}")
                    ])
                    .unwrap();
            }
        }
        conn.execute_batch("COMMIT").unwrap();
    }
    let (status, large_page) = get_json(
        &client,
        &server,
        &admin,
        &format!("/api/workspaces/{large_id}/topology?limit=500"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(large_page["assets"].as_array().unwrap().len(), 500);
    assert_eq!(large_page["totals"]["asset_count"], 501);
    assert_eq!(large_page["page"]["has_more"], true);
    assert_eq!(large_page["graph_complete"], false);
    assert_eq!(large_page["links_complete"], true);
    assert_eq!(large_page["layout"]["complete"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overview_combines_workspace_counts_and_readiness() {
    let (client, server, admin) = start().await;
    let workspace_id = default_workspace(&server);
    let _device = register(&client, &server, &admin, "192.0.2.62").await;
    let switch = create_asset(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({"kind": "switch", "name": "Switch"}),
    )
    .await;
    let server_asset = create_asset(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({"kind": "server", "name": "Server"}),
    )
    .await;
    create_link(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({
            "source": {"asset_id": switch["asset_id"]},
            "target": {"asset_id": server_asset["asset_id"]},
            "relation": "physical"
        }),
    )
    .await;

    let (status, overview) = get_json(
        &client,
        &server,
        &admin,
        &format!("/api/workspaces/{workspace_id}/overview"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(overview["workspace_id"], workspace_id);
    assert_eq!(
        overview["asset_counts"],
        json!({
            "router": 1,
            "switch": 1,
            "access_point": 0,
            "server": 1,
            "host": 0,
            "unknown": 0
        })
    );
    let managed = &overview["managed_device_counts"];
    for bucket in ["ready", "degraded", "starting", "stopped"] {
        assert!(managed[bucket].is_u64(), "{bucket}");
    }
    assert_eq!(
        managed["ready"].as_u64().unwrap()
            + managed["degraded"].as_u64().unwrap()
            + managed["starting"].as_u64().unwrap()
            + managed["stopped"].as_u64().unwrap(),
        1
    );
    assert_eq!(overview["unmonitored_asset_count"], 2);
    assert_eq!(
        overview["link_counts"],
        json!({"manual": 1, "observed": 0, "inferred": 0})
    );

    let (status, _) = get_json(
        &client,
        &server,
        &admin,
        &format!("/api/workspaces/{UNKNOWN_WORKSPACE}/overview"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn moved_and_deleted_assets_follow_membership_scope() {
    let (client, server, admin) = start().await;
    let source = create_workspace(&client, &server, &admin, "Move source").await;
    let target = create_workspace(&client, &server, &admin, "Move target").await;
    let source_id = source["workspace_id"].as_str().unwrap();
    let target_id = target["workspace_id"].as_str().unwrap();
    let device = register(&client, &server, &admin, "192.0.2.63").await;
    let device_id = device["device_id"].as_str().unwrap();
    let asset_id = device["asset_id"].as_str().unwrap().to_string();
    // Registration lands in the default workspace; establish the source scope
    // through the supported membership route.
    let (status, _) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("/api/workspaces/{source_id}/devices/{device_id}"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, detail) = get_json(
        &client,
        &server,
        &admin,
        &format!("/api/managed-devices/{device_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["workspace_id"], source_id);

    let (status, moved) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("/api/workspaces/{target_id}/devices/{device_id}"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_eq!(moved["workspace_id"], target_id);

    let (status, _) = get_json(
        &client,
        &server,
        &admin,
        &format!("/api/workspaces/{source_id}/assets/{asset_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, asset) = get_json(
        &client,
        &server,
        &admin,
        &format!("/api/workspaces/{target_id}/assets/{asset_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(asset["workspace_id"], target_id);
    assert_eq!(asset["managed"], true);

    let (status, _) = send_without_body(
        &client,
        &server,
        &admin,
        reqwest::Method::DELETE,
        &format!("/api/managed-devices/{device_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, response) = get_json(
        &client,
        &server,
        &admin,
        &format!("/api/workspaces/{target_id}/assets/{asset_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error_code(&response), "not_found");
    let (status, _) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("/api/workspaces/{target_id}/assets/{asset_id}"),
        json!({"name": "Deleted", "expected_revision": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_layout_rows_are_excluded_after_a_direct_membership_move() {
    let (client, server, admin) = start().await;
    let source = create_workspace(&client, &server, &admin, "Stale source").await;
    let target = create_workspace(&client, &server, &admin, "Stale target").await;
    let source_id = source["workspace_id"].as_str().unwrap().to_string();
    let target_id = target["workspace_id"].as_str().unwrap().to_string();
    let device = register(&client, &server, &admin, "192.0.2.64").await;
    let asset_id = device["asset_id"].as_str().unwrap().to_string();
    // Registration starts in the default workspace; move it to the source
    // workspace through the supported API before positioning it.
    let (status, _) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!(
            "/api/workspaces/{source_id}/devices/{}",
            device["device_id"].as_str().unwrap()
        ),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, saved) = send_api_json(
        &client,
        &server,
        &admin,
        reqwest::Method::PUT,
        &format!("/api/workspaces/{source_id}/layout"),
        json!({
            "expected_revision": 0,
            "viewport": {"x": 0.0, "y": 0.0, "zoom": 1.0},
            "positions": [{"asset_id": asset_id, "x": 7.0, "y": 8.0}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");

    // A direct membership UPDATE bypasses the API's position cleanup, which is
    // only possible because this asset has no links.
    {
        let conn = server.state.traffic_db.test_connection();
        let target_internal = internal_workspace(&conn, &target_id);
        let router_id: i64 = conn
            .query_row(
                "SELECT id FROM routers WHERE internal_uuid = ?1",
                [device["device_id"].as_str().unwrap()],
                |row| row.get(0),
            )
            .unwrap();
        conn.execute(
            "UPDATE workspace_devices SET workspace_id = ?1 WHERE router_id = ?2",
            params![target_internal, router_id],
        )
        .unwrap();
    }

    for (workspace, asset_count, complete) in [(&source_id, 0, true), (&target_id, 1, false)] {
        let (status, layout) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{workspace}/layout"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(layout["positions"], json!([]), "{workspace}");
        assert_eq!(layout["stored_count"], 0);
        assert_eq!(layout["asset_count"], asset_count);
        assert_eq!(layout["complete"], complete, "{workspace}");
        let (status, snapshot) = get_json(
            &client,
            &server,
            &admin,
            &format!("/api/workspaces/{workspace}/topology"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(snapshot["layout"]["positions"], json!([]));
        assert_eq!(snapshot["layout"]["asset_count"], asset_count);
        assert_eq!(snapshot["layout"]["complete"], complete, "{workspace}");
        assert!(
            snapshot["graph_complete"].as_bool().unwrap(),
            "{workspace}: {snapshot}"
        );
    }
}

/// Seeds managed routers, memberships and their assets directly so the overview
/// endpoint can be exercised above the manual/read budgets without per-device
/// registration overhead.
fn seed_managed_devices(conn: &rusqlite::Connection, workspace_internal: i64, count: usize) {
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
                    format!("device/overview-{index:05}"),
                    format!("192.0.2.{}", index % 250 + 1)
                ])
                .unwrap();
            let router_id = conn.last_insert_rowid();
            membership
                .execute(params![router_id, workspace_internal])
                .unwrap();
            asset
                .execute(params![
                    format!("asset-overview-{index:05}"),
                    router_id,
                    format!("Device {index}")
                ])
                .unwrap();
        }
    }
    conn.execute_batch("COMMIT").unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overview_reports_empty_and_large_workspaces_with_all_count_keys() {
    let (client, server, admin) = start().await;
    let workspace_id = default_workspace(&server);
    let path = format!("/api/workspaces/{workspace_id}/overview");

    let (status, empty) = get_json(&client, &server, &admin, &path).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty["workspace_id"], workspace_id);
    assert_eq!(
        empty["asset_counts"],
        json!({
            "router": 0,
            "switch": 0,
            "access_point": 0,
            "server": 0,
            "host": 0,
            "unknown": 0
        })
    );
    assert_eq!(
        empty["managed_device_counts"],
        json!({"ready": 0, "degraded": 0, "starting": 0, "stopped": 0})
    );
    assert_eq!(empty["unmonitored_asset_count"], 0);
    assert_eq!(
        empty["link_counts"],
        json!({"manual": 0, "observed": 0, "inferred": 0})
    );

    {
        let conn = server.state.traffic_db.test_connection();
        let workspace_internal = internal_workspace(&conn, &workspace_id);
        seed_managed_devices(&conn, workspace_internal, 20_000);
    }
    let (status, large) = get_json(&client, &server, &admin, &path).await;
    assert_eq!(status, StatusCode::OK, "{large}");
    assert_eq!(large["asset_counts"]["router"], 20_000);
    assert_eq!(
        large["managed_device_counts"],
        json!({
            "ready": 0,
            "degraded": 0,
            "starting": 0,
            "stopped": 20_000
        })
    );
    assert_eq!(large["unmonitored_asset_count"], 0);
    assert_eq!(
        large["link_counts"],
        json!({"manual": 0, "observed": 0, "inferred": 0})
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manual_names_and_port_labels_reject_nul_without_partial_writes() {
    let (client, server, admin) = start().await;
    let workspace_id = default_workspace(&server);
    let base = format!("/api/workspaces/{workspace_id}/assets");
    let asset = create_asset(
        &client,
        &server,
        &admin,
        &workspace_id,
        json!({"kind": "switch", "name": "Valid switch"}),
    )
    .await;
    let asset_id = asset["asset_id"].as_str().unwrap().to_string();
    let invalid_names = ["\0Edge", "Edge\0Switch", "Edge\0"];

    for name in invalid_names {
        let (status, response) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::POST,
            &base,
            json!({"kind": "switch", "name": name}),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
        assert_eq!(error_code(&response), "invalid_data");
    }
    let (_, page) = get_json(&client, &server, &admin, &base).await;
    assert_eq!(page["total"], 1, "invalid manual names are never stored");

    for name in invalid_names {
        let (status, response) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &format!("{base}/{asset_id}"),
            json!({"name": name, "expected_revision": 0}),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
        assert_eq!(error_code(&response), "invalid_data");
    }
    let (_, unchanged) = get_json(&client, &server, &admin, &format!("{base}/{asset_id}")).await;
    assert_eq!(unchanged["name"], "Valid switch");
    assert_eq!(unchanged["revision"], 0);

    let port = create_port(
        &client,
        &server,
        &admin,
        &workspace_id,
        &asset_id,
        json!({"label": "Port 1"}),
    )
    .await;
    let port_id = port["port_id"].as_str().unwrap().to_string();
    let ports_base = format!("{base}/{asset_id}/ports");
    for label in invalid_names {
        let (status, response) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::POST,
            &ports_base,
            json!({"label": label}),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
        assert_eq!(error_code(&response), "invalid_data");
    }
    let (_, page) = get_json(&client, &server, &admin, &ports_base).await;
    assert_eq!(page["total"], 1, "invalid manual labels are never stored");

    for label in invalid_names {
        let (status, response) = send_api_json(
            &client,
            &server,
            &admin,
            reqwest::Method::PUT,
            &format!("{ports_base}/{port_id}"),
            json!({"label": label, "expected_revision": 0}),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{response}");
        assert_eq!(error_code(&response), "invalid_data");
    }
    let (_, page) = get_json(&client, &server, &admin, &ports_base).await;
    assert_eq!(page["ports"][0]["label"], "Port 1");
    assert_eq!(page["ports"][0]["revision"], 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_topology_read_returns_503_and_releases_its_permit() {
    let mut state = AppState::for_test(ServiceConfig::test_defaults(), offline_connector());
    state.topology_query_limit = Arc::new(tokio::sync::Semaphore::new(1));
    let state = Arc::new(state);
    let started = Arc::new(tokio::sync::Notify::new());
    let started_in_query = started.clone();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_in_query = stop.clone();

    let in_flight = tokio::spawn({
        let state = state.clone();
        async move {
            crate::api::topology::run_topology_read(&state, move |control| {
                started_in_query.notify_one();
                while !stop_in_query.load(std::sync::atomic::Ordering::Relaxed) {
                    control.check()?;
                    std::thread::yield_now();
                }
                Ok::<_, crate::db::TopologyError>(())
            })
            .await
        }
    });
    started.notified().await;

    let limited =
        crate::api::topology::run_topology_read(&state, |_| Ok::<_, crate::db::TopologyError>(()))
            .await;
    assert!(
        matches!(
            limited,
            Err(crate::error::AppError::RateLimited {
                retry_after_secs: 1
            })
        ),
        "{limited:?}"
    );

    state.shutdown_tx.send_replace(true);
    let interrupted = in_flight.await.unwrap();
    assert!(
        matches!(
            interrupted,
            Err(crate::error::AppError::InvalidRequest {
                status: StatusCode::SERVICE_UNAVAILABLE,
                code: "topology_query_cancelled",
                ..
            })
        ),
        "{interrupted:?}"
    );

    state.shutdown_tx.send_replace(false);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    tokio::time::timeout(Duration::from_secs(5), async {
        while state.topology_query_limit.available_permits() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the cancelled query must release its permit");

    let recovered =
        crate::api::topology::run_topology_read(&state, |_| Ok::<_, crate::db::TopologyError>(()))
            .await;
    assert!(recovered.is_ok(), "{recovered:?}");
}
