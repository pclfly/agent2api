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
fn v39_summary_index_upgrade_covers_report_queries_and_preserves_results() {
    let conn = Connection::open_in_memory().unwrap();
    let mut cleaned = 0;
    for v in 1..=39 {
        apply_version(&conn, v, &mut cleaned).unwrap();
    }
    conn.pragma_update(None, "user_version", 39).unwrap();
    conn.execute_batch(
        "INSERT INTO requests (ts, model, upstream_model, status, error, is_test, origin,
                               total_tokens, cache_read_tokens, prompt_tokens, completion_tokens)
         VALUES (100, 'test', 'wire', 200, NULL, 1, 'gateway', 10, 2, 7, 3),
                (200, 'running', 'wire', 0, NULL, 0, 'gateway', 10, 2, 7, 3),
                (300, 'ok', 'wire', 200, NULL, 0, 'gateway', 10, 2, 7, 3),
                (400, 'failed', 'wire', 500, NULL, 0, 'gateway', 10, 2, 6, 4),
                (500, 'interrupted', 'wire', 200, '', 0, 'gateway', 10, 2, 5, 5),
                (600, 'local', 'wire', 201, NULL, 0, 'local_direct', 10, 2, 4, 6),
                (99, 'old', 'wire', 200, NULL, 0, 'gateway', 10, 2, 7, 3),
                (901, 'future', 'wire', 200, NULL, 0, 'gateway', 10, 2, 7, 3);",
    )
    .unwrap();

    // Keep the projection and predicates aligned with cache_report::select_summary_rows.
    let summary_sql = "SELECT ts, model, upstream_model, total_tokens, cache_read_tokens, \
                       prompt_tokens, completion_tokens, \
                       (status >= 200 AND status < 300 AND error IS NULL) \
                       FROM requests WHERE ts >= 100 AND ts <= 900 \
                       AND is_test = 0 AND status <> 0";
    let select = |sql: &str| {
        let mut rows = conn
            .prepare(sql)
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, bool>(7)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        rows.sort_unstable();
        rows
    };
    let before = select(summary_sql);
    assert_eq!(
        before,
        [(300, 3, true), (400, 4, false), (500, 5, false), (600, 6, true)]
    );

    migrate(&conn).unwrap();
    assert_eq!(version(&conn), SCHEMA_VERSION);
    assert_eq!(select(summary_sql), before);
    for (origin_clause, expected, expected_cache) in [
        ("", before.clone(), (8, 22)),
        (" AND origin = 'gateway'", before[..3].to_vec(), (6, 18)),
        (" AND origin = 'local_direct'", before[3..].to_vec(), (2, 4)),
    ] {
        let sql = format!("{summary_sql}{origin_clause}");
        assert_eq!(select(&sql), expected);
        // The cache-window aggregate also runs under the shared database lock.
        let cache_sql = format!(
            "SELECT COALESCE(SUM(CASE WHEN ts >= 300 THEN cache_read_tokens END), 0), \
             COALESCE(SUM(CASE WHEN ts >= 300 THEN prompt_tokens END), 0) \
             FROM requests WHERE ts >= 100 AND ts <= 900 AND is_test = 0{origin_clause}"
        );
        let cache: (i64, i64) = conn
            .query_row(&cache_sql, [], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap();
        assert_eq!(cache, expected_cache);
        for query in [&sql, &cache_sql] {
            let plan: Vec<String> = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
                .unwrap()
                .query_map([], |row| row.get(3))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            assert!(
                plan.iter()
                    .any(|step| step.contains("USING COVERING INDEX idx_requests_summary")),
                "query={query}, plan={plan:?}"
            );
        }
    }
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM requests", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 8);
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
        assert_eq!(version(&conn), SCHEMA_VERSION);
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
        assert_eq!(version(&conn), SCHEMA_VERSION);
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
fn bridge_refuses_false_api_key_usage_shape_and_resumes_from_v40() -> rusqlite::Result<()> {
    let conn = collision_fixture(25, true, true, false)?;
    let daily = cells(&conn, OLD_DAILY)?;
    // The official CREATE TABLE IF NOT EXISTS and its index could both succeed on this shape.
    conn.execute_batch("CREATE TABLE api_key_usage_events(key_id TEXT, ts INTEGER);")?;
    assert!(migrate(&conn).is_err());
    // v38 的 `CREATE TABLE IF NOT EXISTS` 会放过这张同名但缺列的表，直到 v41 的覆盖索引
    // 才暴露出来：这是本次上游把 v38 之后的索引加强后，桥接失败点后移的既有行为。
    assert_eq!(version(&conn), 40);
    assert!(conn.is_autocommit());
    let idx_cols: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_index_info('idx_api_key_usage_events_key_ts')",
        [],
        |r| r.get(0),
    )?;
    // v41 的四列覆盖索引随事务回滚，只剩 v38 建的两列版本。
    assert_eq!(idx_cols, 2);
    assert_eq!(cells(&conn, OLD_DAILY)?, daily);
    // 修好这张表（补上 v41 索引用到的两列）后从 v40 继续，不改写已提交的版本号。
    conn.execute_batch(
        "ALTER TABLE api_key_usage_events ADD COLUMN tokens INTEGER NOT NULL DEFAULT 0; \
         ALTER TABLE api_key_usage_events ADD COLUMN requests INTEGER NOT NULL DEFAULT 1;",
    )?;
    migrate(&conn)?;
    assert_eq!(version(&conn), SCHEMA_VERSION);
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
    assert_eq!(version(&conn), SCHEMA_VERSION);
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
    assert_eq!(version(&conn), SCHEMA_VERSION);
    Ok(())
}

#[test]
fn v40_to_v41_indexes_cover_checkin_requests_and_key_usage_queries() {
    let conn = Connection::open_in_memory().unwrap();
    let mut cleaned = 0;
    for v in 1..=40 {
        apply_version(&conn, v, &mut cleaned).unwrap();
    }
    conn.pragma_update(None, "user_version", 40).unwrap();

    migrate(&conn).unwrap();
    assert_eq!(version(&conn), SCHEMA_VERSION);

    let explain = |sql: &str| -> Vec<String> {
        conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map([], |row| row.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };

    let checkin_provider = explain(
        "SELECT row_id FROM checkin_records WHERE provider = 'workbuddy' ORDER BY ts DESC, row_id DESC LIMIT 50",
    );
    assert!(
        checkin_provider.iter().any(|s| s.contains("idx_checkin_records_provider_ts")),
        "plan={checkin_provider:?}"
    );

    let checkin_outcome = explain(
        "SELECT row_id FROM checkin_records WHERE outcome = 'failed' ORDER BY ts DESC, row_id DESC LIMIT 50",
    );
    assert!(
        checkin_outcome.iter().any(|s| s.contains("idx_checkin_records_outcome_ts")),
        "plan={checkin_outcome:?}"
    );

    let checkin_source = explain(
        "SELECT row_id FROM checkin_records WHERE source = 'schedule' ORDER BY ts DESC, row_id DESC LIMIT 50",
    );
    assert!(
        checkin_source.iter().any(|s| s.contains("idx_checkin_records_source_ts")),
        "plan={checkin_source:?}"
    );

    let req_provider = explain(
        "SELECT row_id FROM requests WHERE provider = 'workbuddy' ORDER BY ts DESC, row_id DESC LIMIT 50",
    );
    assert!(
        req_provider.iter().any(|s| s.contains("idx_requests_provider_ts")),
        "plan={req_provider:?}"
    );

    let key_usage_all = explain(
        "SELECT key_id, COALESCE(SUM(CASE WHEN ts >= 100 AND ts < 200 THEN tokens ELSE 0 END), 0), \
         COALESCE(SUM(requests), 0) FROM api_key_usage_events GROUP BY key_id",
    );
    assert!(
        key_usage_all
            .iter()
            .any(|s| s.contains("USING COVERING INDEX idx_api_key_usage_events_key_ts")),
        "plan={key_usage_all:?}"
    );

    let key_usage_one = explain(
        "SELECT COALESCE(SUM(tokens), 0), COALESCE(SUM(requests), 0) \
         FROM api_key_usage_events WHERE key_id = 'k1'",
    );
    assert!(
        key_usage_one
            .iter()
            .any(|s| s.contains("USING COVERING INDEX idx_api_key_usage_events_key_ts")),
        "plan={key_usage_one:?}"
    );

    let flow_running = explain(
        "SELECT row_id FROM requests WHERE status = 0 AND error IS NULL AND ts >= 1000 \
         ORDER BY ts DESC, row_id DESC LIMIT 100",
    );
    assert!(
        flow_running.iter().any(|s| s.contains("idx_requests_status"))
            && !flow_running.iter().any(|s| s.contains("TEMP B-TREE")),
        "plan={flow_running:?}"
    );

    let flow_window = explain(
        "SELECT row_id FROM requests WHERE (status <> 0 OR error IS NOT NULL) \
         AND (ts + CASE WHEN duration_ms > 0 THEN duration_ms ELSE 0 END) >= 1000",
    );
    assert!(
        flow_window.iter().any(|s| s.contains("idx_requests_finished_ts")),
        "plan={flow_window:?}"
    );

    let replays_all = explain(
        "SELECT row_id FROM requests WHERE route IS NOT NULL ORDER BY ts DESC, row_id DESC LIMIT 50",
    );
    assert!(
        replays_all.iter().any(|s| s.contains("idx_requests_route_ts")),
        "plan={replays_all:?}"
    );

    let replays_model = explain(
        "SELECT row_id FROM requests WHERE route IS NOT NULL AND model = 'claude-sonnet' COLLATE NOCASE \
         ORDER BY ts DESC, row_id DESC LIMIT 50",
    );
    assert!(
        replays_model.iter().any(|s| s.contains("idx_requests_route_model_ts")),
        "plan={replays_model:?}"
    );
}

#[test]
fn v42_to_v43_indexes_cover_million_logs_and_requests() {
    let conn = Connection::open_in_memory().unwrap();
    let mut cleaned = 0;
    for v in 1..=42 {
        apply_version(&conn, v, &mut cleaned).unwrap();
    }
    conn.pragma_update(None, "user_version", 42).unwrap();

    // 插入一条旧版例行日志与一条异常插件日志，验证 v43 一次性回填 routine 与索引命中。
    conn.execute(
        "INSERT INTO logs (id, ts, level, category, message, data) \
         VALUES (1, 1700000001000, 'info', 'server', '[LocalDirect] 已导入 3 条本机直连请求', NULL), \
                (2, 1700000002000, 'error', 'account', '余额查询超时', '{\"provider\":\"workbuddy\"}')",
        [],
    )
    .unwrap();

    migrate(&conn).unwrap();
    assert_eq!(version(&conn), SCHEMA_VERSION);

    let routine1: i64 = conn
        .query_row("SELECT routine FROM logs WHERE id = 1", [], |row| row.get(0))
        .unwrap();
    let routine2: i64 = conn
        .query_row("SELECT routine FROM logs WHERE id = 2", [], |row| row.get(0))
        .unwrap();
    assert_eq!(routine1, 1);
    assert_eq!(routine2, 0);

    let explain = |sql: &str| -> Vec<String> {
        conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map([], |row| row.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };

    let logs_important = explain(
        "SELECT id FROM logs WHERE level <> 'debug' AND routine = 0 ORDER BY id DESC LIMIT 50",
    );
    assert!(
        logs_important.iter().any(|s| s.contains("idx_logs_important_id")),
        "plan={logs_important:?}"
    );

    let logs_stats = explain("SELECT level, category, COUNT(*) FROM logs GROUP BY level, category");
    assert!(
        logs_stats
            .iter()
            .any(|s| s.contains("idx_logs_level_category_routine")),
        "plan={logs_stats:?}"
    );

    let logs_important_error = explain(
        "SELECT id FROM logs WHERE level <> 'debug' AND routine = 0 AND level = 'error' ORDER BY id DESC LIMIT 50",
    );
    assert!(
        logs_important_error
            .iter()
            .any(|s| s.contains("idx_logs_important_level_id")),
        "plan={logs_important_error:?}"
    );

    let req_running = explain("SELECT COUNT(*) FROM requests WHERE status = 0");
    assert!(
        req_running.iter().any(|s| s.contains("idx_requests_status")),
        "plan={req_running:?}"
    );

    let req_ok = explain(
        "SELECT row_id FROM requests WHERE status >= 200 AND status < 300 AND error IS NULL ORDER BY ts DESC, row_id DESC LIMIT 50",
    );
    assert!(
        req_ok.iter().any(|s| s.contains("idx_requests_ok_ts"))
            && !req_ok.iter().any(|s| s.contains("TEMP B-TREE")),
        "plan={req_ok:?}"
    );

    let req_failed = explain(
        "SELECT row_id FROM requests WHERE status <> 0 AND (status < 200 OR status >= 300 OR error IS NOT NULL) ORDER BY ts DESC, row_id DESC LIMIT 50",
    );
    assert!(
        req_failed.iter().any(|s| s.contains("idx_requests_failed_ts"))
            && !req_failed.iter().any(|s| s.contains("TEMP B-TREE")),
        "plan={req_failed:?}"
    );

    let req_non_stream = explain(
        "SELECT COUNT(*) FROM requests WHERE is_stream = 0 AND ts >= 1700000000000 AND ts < 1700001000000",
    );
    assert!(
        req_non_stream
            .iter()
            .any(|s| s.contains("idx_requests_non_stream_ts")),
        "plan={req_non_stream:?}"
    );
}

#[test]
fn v43_to_v44_adds_decode_status_preserving_existing_rows() {
    let conn = Connection::open_in_memory().unwrap();
    let mut cleaned = 0;
    for v in 1..=43 {
        apply_version(&conn, v, &mut cleaned).unwrap();
    }
    conn.pragma_update(None, "user_version", 43).unwrap();
    conn.execute(
        "INSERT INTO requests (ts, model, status, decode_tokens, decode_ms) \
         VALUES (1700000001000, 'deepseek-v4.1-flash', 200, 120, 600)",
        [],
    )
    .unwrap();

    migrate(&conn).unwrap();
    assert_eq!(version(&conn), SCHEMA_VERSION);

    let (tokens, ms, status): (Option<i64>, Option<i64>, String) = conn
        .query_row(
            "SELECT decode_tokens, decode_ms, decode_status FROM requests WHERE ts = 1700000001000",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(tokens, Some(120));
    assert_eq!(ms, Some(600));
    assert_eq!(status, "");
}
