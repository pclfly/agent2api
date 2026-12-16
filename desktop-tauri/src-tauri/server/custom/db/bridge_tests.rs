//! 分支 schema 桥接的回归测试。
//!
//! 由 `custom/db/bridge.rs` 以 `#[cfg(test)] #[path = "bridge_tests.rs"] mod tests;`
//! 挂载，因此模块路径是 `server::db::schema::bridge::tests` —— 它是 `schema` 的后代，
//! 可以直接调用 `schema` 里私有的 `apply_version`，不必为测试放宽可见性。
//! 放在 `custom/` 是为了让官方的 `db/schema_tests.rs` 保持与上游逐字节一致。

use super::super::*;

// 官方 schema_tests.rs 里那份 `version` 是私有的测试子模块项，跨模块拿不到；
// 桥接测试自己带一份同样四行的实现。
fn version(conn: &Connection) -> i64 {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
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
        conn.execute_batch(include_str!(
            "../../src/server/db/schema_client_identification.sql"
        ))?;
        conn.execute(
            "UPDATE requests SET client_evidence=?1 WHERE id='fraction'",
            [r#"{ "future": [3,2,1] }"#],
        )?;
    }
    if images {
        conn.execute_batch(include_str!("../../src/server/db/schema_tool_images.sql"))?;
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
    for official in [None, Some(38), Some(SCHEMA_VERSION)] {
        let conn = if let Some(start) = official {
            let c = collision_fixture(25, false, true, true)?;
            // Post-25 DDL comes from the official chain; never install credit_source in the fixture.
            for v in 26..=start {
                apply_version(&c, v, &mut 0)?;
            }
            c.pragma_update(None, "user_version", start)?;
            assert!(c.prepare("SELECT credit_source FROM requests LIMIT 0").is_err());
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
