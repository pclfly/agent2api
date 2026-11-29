use super::*;

fn version(conn: &Connection) -> i64 {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}

fn table_names(conn: &Connection) -> Vec<String> {
    conn.prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn every_supported_schema_version_can_upgrade_without_losing_accounts() {
    for old in 1..=SCHEMA_VERSION {
        let conn = Connection::open_in_memory().unwrap();
        let mut cleaned = 0;
        for version in 1..=old {
            apply_version(&conn, version, &mut cleaned).unwrap();
        }
        conn.pragma_update(None, "user_version", old).unwrap();
        let data = r#"{"id":"kept","accessToken":"secret","future":{"keep":true}}"#;
        conn.execute(
            "INSERT INTO accounts(id,provider,priority,enabled,added_at,data) VALUES ('kept','workbuddy',7,1,0,?1)",
            [data],
        ).unwrap();
        migrate(&conn).unwrap();
        assert_eq!(version(&conn), SCHEMA_VERSION, "from={old}");
        let stored: String = conn
            .query_row("SELECT data FROM accounts WHERE id='kept'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(stored, data, "from={old}");
        let tables = table_names(&conn);
        migrate(&conn).unwrap();
        assert_eq!(table_names(&conn), tables, "二次升级应为空操作：from={old}");
    }
}

#[test]
fn newer_database_is_rejected_before_any_schema_or_data_change() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE future_data(value TEXT); INSERT INTO future_data VALUES ('keep');",
    )
    .unwrap();
    conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    let before = table_names(&conn);
    assert!(migrate(&conn).is_err());
    assert_eq!(version(&conn), SCHEMA_VERSION + 1);
    assert_eq!(table_names(&conn), before);
    assert_eq!(
        conn.query_row("SELECT value FROM future_data", [], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "keep"
    );
}

#[test]
fn migration_failure_does_not_advance_the_version_and_can_be_retried() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(V1_SCHEMA).unwrap();
    conn.pragma_update(None, "user_version", 1).unwrap();
    conn.execute_batch("ALTER TABLE requests RENAME TO held_requests;")
        .unwrap();
    assert!(migrate(&conn).is_err());
    assert_eq!(version(&conn), 1);
    assert!(conn.is_autocommit());
    conn.execute_batch("ALTER TABLE held_requests RENAME TO requests;")
        .unwrap();
    migrate(&conn).unwrap();
    assert_eq!(version(&conn), SCHEMA_VERSION);
}

#[test]
fn v36_migrates_local_direct_antigravity_requests_and_daily_provider_stats() {
    let conn = Connection::open_in_memory().unwrap();
    let mut cleaned = 0;
    for v in 1..=35 {
        apply_version(&conn, v, &mut cleaned).unwrap();
    }
    conn.pragma_update(None, "user_version", 35).unwrap();

    conn.execute(
        "INSERT INTO requests (id, ts, model, account_id, account_name, status, provider, client, origin) \
         VALUES ('req-ld-1', 1760000000000, 'gemini-4-neon', 'local-direct', '本机直连', 200, 'local-direct', 'Antigravity', 'local_direct')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO local_direct_refs (request_id, agent_id, root_kind, source_key, ts) \
         VALUES ('req-ld-1', 'antigravity', 'desktop', 'k-1', 1760000000000)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO requests (id, ts, model, account_id, account_name, status, provider, client, origin) \
         VALUES ('req-ld-2', 1760000001000, 'gemini-4-neon', 'local-direct:antigravity:custom@example.com', '我的号', 200, 'local-direct', 'Antigravity', 'local_direct')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO local_direct_refs (request_id, agent_id, root_kind, source_key, ts) \
         VALUES ('req-ld-2', 'antigravity', 'cli', 'k-2', 1760000001000)",
        [],
    )
    .unwrap();

    let daily_stats = serde_json::json!([
        {"provider": "antigravity", "requests": 2, "successful": 2, "tokens": 100, "costUsd": 0.1, "unpricedRequests": 0},
        {"provider": "local-direct", "requests": 3, "successful": 3, "tokens": 250, "costUsd": 0.25, "unpricedRequests": 1}
    ])
    .to_string();
    conn.execute(
        "INSERT INTO request_daily (date, requests, successful, tokens, provider_stats) \
         VALUES ('2026-11-26', 5, 5, 350, ?1)",
        [daily_stats],
    )
    .unwrap();

    migrate(&conn).unwrap();
    assert_eq!(version(&conn), SCHEMA_VERSION);

    let (p1, aid1, aname1): (String, String, String) = conn
        .query_row(
            "SELECT provider, account_id, account_name FROM requests WHERE id='req-ld-1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(p1, "antigravity");
    assert_eq!(aid1, "local-direct:antigravity:desktop");
    assert_eq!(aname1, "桌面版");

    let (p2, aid2, aname2): (String, String, String) = conn
        .query_row(
            "SELECT provider, account_id, account_name FROM requests WHERE id='req-ld-2'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(p2, "antigravity");
    assert_eq!(aid2, "local-direct:antigravity:custom@example.com");
    assert_eq!(aname2, "我的号");

    let merged_raw: String = conn
        .query_row(
            "SELECT provider_stats FROM request_daily WHERE date='2026-11-26'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let merged: Vec<serde_json::Value> = serde_json::from_str(&merged_raw).unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0]["provider"], "antigravity");
    assert_eq!(merged[0]["requests"], 5);
    assert_eq!(merged[0]["successful"], 5);
    assert_eq!(merged[0]["tokens"], 350);
    assert_eq!(merged[0]["unpricedRequests"], 1);
}

const LOCAL_SOURCE_DDL: &str =
    "ALTER TABLE requests ADD COLUMN credit_source TEXT NOT NULL DEFAULT '';";
const OLD_DAILY: &str = "SELECT date, requests, successful, tokens, cache_hit_tokens, cache_input_tokens, \
    model_tokens, provider_stats, account_stats, client_stats, api_key_stats, source_stats_version FROM request_daily ORDER BY date";
const KEEP_REQUESTS: &str = "SELECT row_id, id, ts, model, credit FROM requests ORDER BY row_id";
const KEEP_SOURCE: &str = "SELECT credit_source FROM requests ORDER BY row_id";
const KEEP_EVIDENCE: &str = "SELECT client_evidence FROM requests ORDER BY row_id";
const OBJECTS: &str = "SELECT type, name, sql FROM sqlite_schema ORDER BY type, name";

fn cells(conn: &Connection, sql: &str) -> rusqlite::Result<Vec<Vec<rusqlite::types::Value>>> {
    let mut stmt = conn.prepare(sql)?;
    let width = stmt.column_count();
    let rows = stmt.query_map([], |r| (0..width).map(|i| r.get(i)).collect())?;
    rows.collect()
}

// 只用双方共用的 1..23 打底。撞号部分独立按 1708c93f/e8bed739/c176df7c 的历史
// DDL 构造，不调用待测的桥接器构造起始状态；日报日期刻意不在请求明细里。
fn collision_fixture(
    old: i64,
    source: bool,
    evidence: bool,
    images: bool,
) -> rusqlite::Result<Connection> {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch("PRAGMA foreign_keys=ON;")?;
    for v in 1..=23 {
        apply_version(&conn, v, &mut 0)?;
    }
    conn.execute_batch("INSERT INTO requests(row_id,id,ts,model,credit) VALUES \
        (7,'fraction',123,'test',0.375),(11,'zero',124,'test',0),(13,'none',125,'test',NULL); \
        INSERT INTO request_daily(date,requests,successful,tokens,cache_hit_tokens,cache_input_tokens,\
        model_tokens,provider_stats,account_stats,client_stats,api_key_stats,source_stats_version) VALUES \
        ('2000-01-01',17,13,1234,55,87,'[1]', \
        '[ {\"provider\":\"local-direct\",\"future\":127}, {\"provider\":\"antigravity\",\"tokens\":8} ]', \
        '[2]','[3]','[4]',9);")?;
    if source {
        conn.execute_batch(LOCAL_SOURCE_DDL)?;
        conn.execute_batch(
            "UPDATE requests SET credit_source='estimate' WHERE id='fraction'; \
                            UPDATE requests SET credit_source='reported' WHERE id='zero';",
        )?;
    }
    if evidence {
        conn.execute_batch(include_str!("schema_client_identification.sql"))?;
        conn.execute(
            "UPDATE requests SET client_evidence=?1 WHERE id='fraction'",
            [r#"{ "future": [3,2,1] }"#],
        )?;
    }
    if images {
        conn.execute_batch(include_str!("schema_tool_images.sql"))?;
        conn.execute_batch("INSERT INTO tool_image_jobs(id,owner,request_id,request_hash,operation,provider,model,state,created_at,updated_at,deadline_at,expires_at,result) \
        VALUES('j','o','r','h','edit','fixture','m','done',1,2,3,4,'original'); \
        INSERT INTO tool_image_files VALUES('f','j','image/test',2,3,x'00FF41');")?;
    }
    conn.pragma_update(None, "user_version", old)?;
    Ok(conn)
}

#[test]
fn bridge_upgrades_both_histories_and_preserves_values_and_daily_bytes() -> rusqlite::Result<()> {
    for (v, source, evidence, images) in [
        (24, true, false, false),
        (24, false, true, false),
        (24, true, true, false),
        (25, true, true, false),
        (25, false, true, true),
        (25, true, true, true),
    ] {
        let conn = collision_fixture(v, source, evidence, images)?;
        let requests = cells(&conn, KEEP_REQUESTS)?;
        let daily = cells(&conn, OLD_DAILY)?;
        let sources = if source {
            cells(&conn, KEEP_SOURCE)?
        } else {
            cells(&conn, "SELECT '' FROM requests")?
        };
        let evidences = if evidence {
            cells(&conn, KEEP_EVIDENCE)?
        } else {
            cells(&conn, "SELECT '{}' FROM requests")?
        };
        let mut image_rows = Vec::new();
        for name in ["tool_image_jobs", "tool_image_files"] {
            image_rows.push(if images {
                cells(&conn, &format!("SELECT * FROM {name}"))?
            } else {
                Vec::new()
            });
        }
        migrate(&conn)?;
        let schema_cookie = cells(&conn, "PRAGMA schema_version")?;
        let writes = cells(&conn, "SELECT total_changes()")?;
        migrate(&conn)?;
        assert_eq!(cells(&conn, "PRAGMA schema_version")?, schema_cookie);
        assert_eq!(cells(&conn, "SELECT total_changes()")?, writes);
        assert_eq!(version(&conn), 38);
        assert_eq!(cells(&conn, KEEP_REQUESTS)?, requests);
        assert_eq!(cells(&conn, KEEP_SOURCE)?, sources);
        assert_eq!(cells(&conn, KEEP_EVIDENCE)?, evidences);
        assert_eq!(cells(&conn, OLD_DAILY)?, daily);
        for (i, name) in ["tool_image_jobs", "tool_image_files"].iter().enumerate() {
            assert_eq!(
                cells(&conn, &format!("SELECT * FROM {name}"))?,
                image_rows[i]
            );
        }
        assert!(cells(&conn, "PRAGMA foreign_key_check")?.is_empty());
        conn.prepare(
            "SELECT r.client_protocol,r.upstream_protocol,d.cost_usd,d.unpriced_requests,e.key_id \
            FROM requests r, request_daily d, api_key_usage_events e LIMIT 0",
        )?;
    }
    Ok(())
}

#[test]
fn bridge_new_and_same_version_official_databases_get_writable_defaults() -> rusqlite::Result<()> {
    for official in [false, true] {
        let conn = if official {
            let c = collision_fixture(25, false, true, true)?;
            // Post-25 DDL comes from the official chain; never install credit_source in the fixture.
            for v in 26..=38 {
                apply_version(&c, v, &mut 0)?;
            }
            c.pragma_update(None, "user_version", 38)?;
            c
        } else {
            Connection::open_in_memory()?
        };
        migrate(&conn)?;
        conn.execute_batch("INSERT INTO requests(id,ts,model) VALUES('after',500,'fixture');")?;
        let defaults: (Option<f64>, String, String) = conn.query_row(
            "SELECT credit,credit_source,client_evidence FROM requests WHERE id='after'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(defaults, (None, String::new(), "{}".into()));
        assert_eq!(version(&conn), 38);
        migrate(&conn)?;
    }
    Ok(())
}

#[test]
fn bridge_rejects_contradictory_columns_objects_and_versions_without_changes(
) -> rusqlite::Result<()> {
    for (conn, damage) in [
        (collision_fixture(24,false,false,false)?, ""),
        (collision_fixture(25,false,true,false)?, ""),
        (collision_fixture(38,false,true,true)?, ""), // 官方 v25 形状却冒充 v38。
        (collision_fixture(-1,true,true,false)?, ""),
        (collision_fixture(24,false,true,false)?, "ALTER TABLE requests ADD COLUMN credit_source INTEGER DEFAULT 0;"),
        (collision_fixture(25,true,false,false)?, "ALTER TABLE requests ADD COLUMN client_evidence TEXT NOT NULL DEFAULT '';"),
        (collision_fixture(25,false,true,true)?, "DROP INDEX idx_tool_image_jobs_owner;"),
        (collision_fixture(25,false,true,true)?, "DROP INDEX idx_tool_image_jobs_owner; CREATE INDEX idx_tool_image_jobs_owner ON tool_image_jobs(owner, created_at ASC);"),
        (collision_fixture(25,true,true,false)?, "CREATE VIEW tool_image_jobs AS SELECT 1 AS id;"),
        (collision_fixture(24,true,false,false)?, "ALTER TABLE request_daily RENAME COLUMN api_key_stats TO held;"),
        (collision_fixture(24,true,false,false)?, "ALTER TABLE requests RENAME COLUMN credit TO held_credit; ALTER TABLE requests ADD COLUMN credit REAL DEFAULT 0;"),
    ] {
        conn.execute_batch(damage)?;
        let (old, objects, requests)=(version(&conn),cells(&conn, OBJECTS)?,cells(&conn, KEEP_REQUESTS)?);
        assert!(migrate(&conn).is_err());
        assert!(conn.is_autocommit());
        assert_eq!(version(&conn),old);
        assert_eq!(cells(&conn, OBJECTS)?,objects);
        assert_eq!(cells(&conn, KEEP_REQUESTS)?,requests);
    }
    Ok(())
}

#[test]
fn bridge_refuses_false_v38_before_committing_and_resumes_from_v37() -> rusqlite::Result<()> {
    let conn = collision_fixture(25, true, true, false)?;
    let daily = cells(&conn, OLD_DAILY)?;
    // The official CREATE TABLE IF NOT EXISTS and its index could both succeed on this shape.
    conn.execute_batch("CREATE TABLE api_key_usage_events(key_id TEXT, ts INTEGER);")?;
    assert!(migrate(&conn).is_err());
    assert_eq!(version(&conn), 37);
    assert!(conn.is_autocommit());
    assert!(cells(&conn, "SELECT name FROM sqlite_schema WHERE name='idx_api_key_usage_events_key_ts'")?.is_empty());
    assert_eq!(cells(&conn, OLD_DAILY)?, daily);
    conn.execute_batch("ALTER TABLE api_key_usage_events RENAME TO fixture_only;")?;
    migrate(&conn)?;
    assert_eq!(version(&conn), 38);
    assert_eq!(cells(&conn, OLD_DAILY)?, daily);
    Ok(())
}

#[test]
fn bridge_rollback_retry_and_restore() -> rusqlite::Result<()> {
    use rusqlite::backup::{Backup, StepResult};
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    fn copy(src: &Connection, dst: &mut Connection) -> rusqlite::Result<()> {
        assert!(matches!(Backup::new(src, dst)?.step(-1)?, StepResult::Done));
        Ok(())
    }
    fn fail_version_write(c: AuthContext<'_>) -> Authorization {
        if matches!(
            c.action,
            AuthAction::Pragma {
                pragma_name: "user_version",
                pragma_value: Some(_)
            }
        ) {
            Authorization::Deny
        } else {
            Authorization::Allow
        }
    }
    let mut conn = collision_fixture(25, true, true, false)?;
    let mut backup = Connection::open_in_memory()?;
    copy(&conn, &mut backup)?;
    conn.authorizer(Some(fail_version_write))?;
    assert!(migrate(&conn).is_err());
    conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)?;
    assert!(conn.is_autocommit());
    assert_eq!(version(&conn), 25);
    assert_eq!(cells(&conn, OBJECTS)?, cells(&backup, OBJECTS)?);
    migrate(&conn)?;
    assert_eq!(version(&conn), 38);
    copy(&backup, &mut conn)?;
    assert_eq!(version(&conn), 25);
    for sql in [
        OBJECTS,
        KEEP_REQUESTS,
        KEEP_SOURCE,
        KEEP_EVIDENCE,
        OLD_DAILY,
    ] {
        assert_eq!(cells(&conn, sql)?, cells(&backup, sql)?);
    }
    migrate(&conn)?;
    assert_eq!(version(&conn), 38);
    Ok(())
}
