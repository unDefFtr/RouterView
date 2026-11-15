use super::traffic_v4::ManagedRouterBinding;
use super::types::{DatabaseError, DatabaseResult};
use rusqlite::{params, OptionalExtension, Transaction};

#[derive(Debug, Clone)]
pub(crate) struct LegacyImportInput {
    pub connection_configured: bool,
    pub has_legacy_intent: bool,
    pub has_mac_overrides: bool,
    pub router_type: String,
    pub host: String,
    pub port: i64,
    pub scheme: String,
    pub username: String,
    pub accept_invalid_certs: bool,
    pub poll_interval_secs: i64,
    pub hardware_identity: Option<String>,
    pub observed_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImportBinding {
    Bound(ManagedRouterBinding),
    NoDevice,
}

/// Caller must propagate errors and roll back its transaction. RV-004 owns
/// credential/MAC migration and singleton-key removal in `apply`, before completion.
pub(crate) fn import_once<T>(
    tx: &Transaction<'_>,
    i: &LegacyImportInput,
    apply: impl FnOnce(&Transaction<'_>, Option<i64>, bool, bool) -> DatabaseResult<T>,
) -> DatabaseResult<(ImportBinding, Option<T>)> {
    let done: Option<(Option<i64>, bool)> = tx
        .query_row(
            "SELECT router_id,no_device FROM managed_import_completion WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
        )
        .optional()?;
    if let Some((id, empty)) = done {
        return Ok((
            if empty {
                ImportBinding::NoDevice
            } else {
                let id = id.ok_or_else(|| {
                    DatabaseError::Verification("invalid import completion".into())
                })?;
                ImportBinding::Bound(ManagedRouterBinding {
                    router_id: id,
                    runtime_generation: generation(tx, id)?,
                })
            },
            None,
        ));
    }
    let placeholder = !i.connection_configured && (i.has_legacy_intent || i.has_mac_overrides);
    if !i.connection_configured && !placeholder {
        let result = apply(tx, None, false, false)?;
        tx.execute(
            "INSERT INTO managed_import_completion(id, router_id, no_device, completed_at_ms)
             VALUES(1, NULL, 1, ?1)",
            [i.observed_at_ms],
        )?;
        return Ok((ImportBinding::NoDevice, Some(result)));
    }
    let id = match matching_router(tx, i)? {
        Some(id) => id,
        None => create_router(tx, i)?,
    };
    let hardware = i
        .hardware_identity
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    tx.execute(
        "UPDATE routers SET management_state='managed',
             last_seen_at_ms=MAX(last_seen_at_ms, ?1),
             hardware_identity=COALESCE(hardware_identity, ?2),
             identity_source=CASE WHEN ?2 IS NOT NULL THEN 'hardware' ELSE identity_source END
         WHERE id=?3 AND management_state='history_only' AND deleted_at_ms IS NULL",
        params![i.observed_at_ms, hardware, id],
    )?;
    if tx.changes() != 1 {
        return Err(DatabaseError::Verification(
            "cannot bind deleted or non-history router".into(),
        ));
    }
    let gen = acquire_generation(tx, id)?;
    validate_config(i)?;
    tx.execute(
        "INSERT INTO managed_device_config(router_id, router_type, host, port, scheme, username,
         accept_invalid_certs, poll_interval_secs, onboarding_state, revision)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', 0)",
        params![
            id,
            i.router_type,
            i.host,
            i.port,
            i.scheme,
            i.username,
            i.accept_invalid_certs,
            i.poll_interval_secs
        ],
    )?;
    let result = apply(tx, Some(id), i.has_legacy_intent, i.has_mac_overrides)?;
    tx.execute(
        "INSERT INTO managed_import_completion(id, router_id, no_device, completed_at_ms)
         VALUES(1, ?1, 0, ?2)",
        params![id, i.observed_at_ms],
    )?;
    Ok((
        ImportBinding::Bound(ManagedRouterBinding {
            router_id: id,
            runtime_generation: gen,
        }),
        Some(result),
    ))
}
fn matching_router(tx: &Transaction<'_>, i: &LegacyImportInput) -> DatabaseResult<Option<i64>> {
    if let Some(identity) = i
        .hardware_identity
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (count, id): (i64, Option<i64>) = tx.query_row(
            "SELECT COUNT(*), MIN(id) FROM routers
             WHERE hardware_identity=?1 AND management_state='history_only'
               AND internal_uuid <> 'routerview-legacy-unidentified'
               AND fallback_target <> 'legacy://unidentified'",
            [identity],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        return Ok(if count == 1 { id } else { None });
    }
    let target = normalize_target(&i.host);
    if target.is_empty() {
        return Ok(None);
    }
    let mut s = tx.prepare(
        "SELECT id, fallback_target FROM routers WHERE management_state='history_only'
         AND fallback_target <> 'legacy://unidentified'
         AND internal_uuid <> 'routerview-legacy-unidentified'",
    )?;
    let rows = s.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    let mut found = None;
    for row in rows {
        let (id, t) = row?;
        if normalize_target(&t) == target {
            if found.is_some() {
                return Ok(None);
            }
            found = Some(id)
        }
    }
    Ok(found)
}
fn normalize_target(t: &str) -> String {
    let s = t.trim();
    if let Ok(ip) = s.parse::<std::net::IpAddr>() {
        return ip.to_string();
    }
    s.trim_end_matches('.').to_ascii_lowercase()
}
fn create_router(tx: &Transaction<'_>, i: &LegacyImportInput) -> DatabaseResult<i64> {
    let hardware = i
        .hardware_identity
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    tx.execute(
        "INSERT INTO routers(internal_uuid, hardware_identity, fallback_target, identity_source,
         first_seen_at_ms, last_seen_at_ms, management_state, runtime_generation)
         VALUES(?1, ?2, ?3, ?4, ?5, ?5, 'history_only', 0)",
        params![
            uuid::Uuid::new_v4().to_string(),
            hardware,
            i.host,
            if hardware.is_some() {
                "hardware"
            } else {
                "fallback"
            },
            i.observed_at_ms
        ],
    )?;
    Ok(tx.last_insert_rowid())
}
pub(crate) fn register_managed_router(
    tx: &Transaction<'_>,
    mac: Option<&str>,
    target: &str,
    now: i64,
) -> DatabaseResult<ManagedRouterBinding> {
    register_managed_router_with_id(tx, mac, target, now, &uuid::Uuid::new_v4().to_string())
}

/// Registration variant for a server-generated public identity allocated before
/// any connection attempt.
pub(crate) fn register_managed_router_with_id(
    tx: &Transaction<'_>,
    mac: Option<&str>,
    target: &str,
    now: i64,
    internal_uuid: &str,
) -> DatabaseResult<ManagedRouterBinding> {
    let hardware = mac.map(str::trim).filter(|s| !s.is_empty());
    tx.execute(
        "INSERT INTO routers(internal_uuid, hardware_identity, fallback_target, identity_source,
         first_seen_at_ms, last_seen_at_ms, management_state, runtime_generation)
         VALUES(?1, ?2, ?3, ?4, ?5, ?5, 'managed', 0)",
        params![
            internal_uuid,
            hardware,
            target,
            if hardware.is_some() {
                "hardware"
            } else {
                "fallback"
            },
            now
        ],
    )?;
    let id = tx.last_insert_rowid();
    Ok(ManagedRouterBinding {
        router_id: id,
        runtime_generation: acquire_generation(tx, id)?,
    })
}
pub(crate) fn acquire_generation(tx: &Transaction<'_>, id: i64) -> DatabaseResult<i64> {
    let old: i64 = tx.query_row(
        "SELECT runtime_generation FROM routers WHERE id=?1
         AND management_state='managed' AND deleted_at_ms IS NULL",
        [id],
        |r| r.get(0),
    )?;
    let next = old
        .checked_add(1)
        .ok_or_else(|| DatabaseError::Verification("runtime generation overflow".into()))?;
    tx.execute(
        "UPDATE routers SET runtime_generation=?1
         WHERE id=?2 AND management_state='managed' AND deleted_at_ms IS NULL",
        params![next, id],
    )?;
    if tx.changes() != 1 {
        return Err(DatabaseError::Verification(
            "managed router unavailable".into(),
        ));
    }
    Ok(next)
}
fn generation(tx: &Transaction<'_>, id: i64) -> DatabaseResult<i64> {
    Ok(tx.query_row(
        "SELECT runtime_generation FROM routers WHERE id=?1",
        [id],
        |r| r.get(0),
    )?)
}
fn validate_config(i: &LegacyImportInput) -> DatabaseResult<()> {
    if i.router_type != "routeros"
        || i.host.trim().len() > 253
        || !(1..=65535).contains(&i.port)
        || !matches!(i.scheme.as_str(), "http" | "https")
        || i.username.len() > 256
        || i.poll_interval_secs <= 0
        || (i.connection_configured && (i.host.trim().is_empty() || i.username.is_empty()))
    {
        return Err(DatabaseError::InvalidCommand(
            "invalid imported managed connection configuration".into(),
        ));
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    fn setup() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        super::super::schema::apply_migrations(&mut c, 0, None).unwrap();
        c
    }
    fn input() -> LegacyImportInput {
        LegacyImportInput {
            connection_configured: true,
            has_legacy_intent: false,
            has_mac_overrides: false,
            router_type: "routeros".into(),
            host: "router.local".into(),
            port: 443,
            scheme: "https".into(),
            username: "admin".into(),
            accept_invalid_certs: false,
            poll_interval_secs: 30,
            hardware_identity: Some("AA:BB".into()),
            observed_at_ms: 10,
        }
    }
    fn seed(c: &Connection, mac: Option<&str>, target: &str, life: &str) -> i64 {
        c.execute("INSERT INTO routers(internal_uuid,hardware_identity,fallback_target,identity_source,first_seen_at_ms,last_seen_at_ms,management_state,runtime_generation,deleted_at_ms) VALUES(?1,?2,?3,'legacy',1,1,?4,0,?5)",params![uuid::Uuid::new_v4().to_string(),mac,target,life,if life=="deleted"{Some(2i64)}else{None}]).unwrap();
        c.last_insert_rowid()
    }
    fn run(
        c: &mut Connection,
        i: &LegacyImportInput,
    ) -> DatabaseResult<(ImportBinding, Option<()>)> {
        let tx = c.transaction()?;
        let r = import_once(&tx, i, |_, _, _, _| Ok(()))?;
        tx.commit()?;
        Ok(r)
    }
    #[test]
    fn hardware_match_and_ambiguous_create_fresh() {
        let mut c = setup();
        let id = seed(&c, Some("SERIAL-A"), "old", "history_only");
        let mut i = input();
        i.hardware_identity = Some("SERIAL-A".into());
        let (b, _) = run(&mut c, &i).unwrap();
        assert!(matches!(b,ImportBinding::Bound(x) if x.router_id==id));
        let mut c = setup();
        seed(&c, Some("SERIAL-A"), "a", "history_only");
        seed(&c, Some("SERIAL-A"), "b", "history_only");
        i.host = "different".into();
        run(&mut c, &i).unwrap();
        assert_eq!(
            c.query_row("SELECT count(*) FROM routers", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            3
        );
    }
    #[test]
    fn target_match_unidentified_and_placeholder_are_explicit() {
        let mut c = setup();
        let id = seed(&c, None, "ROUTER.LOCAL.", "history_only");
        let mut i = input();
        i.hardware_identity = None;
        i.host = "router.local".into();
        assert!(matches!(run(&mut c,&i).unwrap().0,ImportBinding::Bound(x) if x.router_id==id));
        let mut c = setup();
        let unidentified = seed(&c, None, "legacy://unidentified", "history_only");
        assert!(matches!(
            run(&mut c, &i).unwrap().0,
            ImportBinding::Bound(binding) if binding.router_id != unidentified
        ));
        let mut c = setup();
        i.connection_configured = false;
        i.has_legacy_intent = true;
        i.host.clear();
        i.username.clear();
        assert!(matches!(
            run(&mut c, &i).unwrap().0,
            ImportBinding::Bound(_)
        ));
        assert_eq!(
            c.query_row(
                "SELECT host || ':' || username FROM managed_device_config",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            ":"
        );
        let mut c = setup();
        i.has_legacy_intent = false;
        i.has_mac_overrides = true;
        assert!(matches!(
            run(&mut c, &i).unwrap().0,
            ImportBinding::Bound(_)
        ));
    }
    #[test]
    fn empty_completion_replay_and_address_edits_preserve_original() {
        let mut c = setup();
        let mut i = input();
        i.connection_configured = false;
        let (b, _) = run(&mut c, &i).unwrap();
        assert_eq!(b, ImportBinding::NoDevice);
        let mut changed = input();
        changed.hardware_identity = None;
        changed.host = "edited".into();
        assert_eq!(run(&mut c, &changed).unwrap().0, ImportBinding::NoDevice);
        let mut c = setup();
        let (b, _) = run(&mut c, &input()).unwrap();
        let (again, result) = run(&mut c, &changed).unwrap();
        assert_eq!(again, b);
        assert!(result.is_none());
        assert_eq!(
            c.query_row("SELECT host FROM managed_device_config", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "router.local"
        );
    }
    #[test]
    fn tombstones_are_not_rebound_and_hardware_uniqueness_enforced() {
        let mut c = setup();
        let dead = seed(&c, Some("AA:BB"), "dead", "deleted");
        let (b, _) = run(&mut c, &input()).unwrap();
        assert!(matches!(b,ImportBinding::Bound(x) if x.router_id!=dead));
        let tx = c.transaction().unwrap();
        assert!(register_managed_router(&tx, Some("AA:BB"), "x", 3).is_err());
    }
    #[test]
    fn callback_failure_rolls_back_completion_config_and_version() {
        let mut c = setup();
        let id = seed(&c, Some("AA:BB"), "old", "history_only");
        let tx = c.transaction().unwrap();
        tx.execute_batch("PRAGMA user_version=77").unwrap();
        assert!(import_once::<()>(&tx, &input(), |_, _, _, _| Err(
            DatabaseError::InvalidCommand("forced".into())
        ))
        .is_err());
        drop(tx);
        assert_eq!(
            c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            10
        );
        assert_eq!(
            c.query_row(
                "SELECT management_state FROM routers WHERE id=?1",
                [id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "history_only"
        );
        assert_eq!(
            c.query_row("SELECT count(*) FROM managed_device_config", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            c.query_row("SELECT count(*) FROM managed_import_completion", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
            0
        );
    }
    #[test]
    fn generation_overflow_fails_closed() {
        let mut c = setup();
        let id = seed(&c, None, "overflow", "history_only");
        c.execute(
            "UPDATE routers SET management_state='managed',runtime_generation=?1 WHERE id=?2",
            params![i64::MAX, id],
        )
        .unwrap();
        let tx = c.transaction().unwrap();
        assert!(acquire_generation(&tx, id).is_err());
    }

    #[test]
    fn ambiguous_normalized_target_keeps_both_histories_unmanaged() {
        let mut c = setup();
        let first = seed(&c, None, "ROUTER.LOCAL.", "history_only");
        let second = seed(&c, None, "router.local", "history_only");
        let mut i = input();
        i.hardware_identity = None;
        let ImportBinding::Bound(bound) = run(&mut c, &i).unwrap().0 else {
            panic!("binding missing")
        };
        assert_ne!(bound.router_id, first);
        assert_ne!(bound.router_id, second);
        for id in [first, second] {
            assert_eq!(
                c.query_row(
                    "SELECT management_state FROM routers WHERE id=?1",
                    [id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
                "history_only"
            );
        }
    }

    #[test]
    fn deleting_imported_owner_never_replays_import_and_generation_is_durable() {
        let mut c = setup();
        let ImportBinding::Bound(bound) = run(&mut c, &input()).unwrap().0 else {
            panic!("binding missing")
        };
        let next = {
            let tx = c.transaction().unwrap();
            let next = acquire_generation(&tx, bound.router_id).unwrap();
            tx.commit().unwrap();
            next
        };
        assert_eq!(next, bound.runtime_generation + 1);
        c.execute(
            "UPDATE routers SET management_state='deleted', deleted_at_ms=20,
             runtime_generation=runtime_generation+1 WHERE id=?1",
            [bound.router_id],
        )
        .unwrap();
        let tx = c.transaction().unwrap();
        let (replayed, result) =
            import_once::<()>(&tx, &input(), |_, _, _, _| panic!("replayed ownership")).unwrap();
        assert!(matches!(replayed, ImportBinding::Bound(b) if b.router_id == bound.router_id));
        assert!(result.is_none());
        assert!(acquire_generation(&tx, bound.router_id).is_err());
        let readded = register_managed_router(&tx, Some("AA:BB"), "router.local", 30).unwrap();
        assert_ne!(readded.router_id, bound.router_id);
        assert!(!tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM managed_device_config WHERE router_id=?1)",
                [readded.router_id],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
    }
}
