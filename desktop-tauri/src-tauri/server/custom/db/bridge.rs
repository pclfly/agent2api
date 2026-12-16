//! 分支（fork）schema 桥接：把两条历史共用版本号造成的结构差异补齐。
//!
//! ── 它解决什么问题 ──────────────────────────────────────────
//! 本地定制的 v24 给 `requests` 加了 `credit_source`，官方 v24 加的是
//! `client_evidence`；本地 v25 又有 `client_evidence` 兼容处理，官方 v25 建的是
//! 图片任务表。两边用了相同版本号却不是同一套结构，所以**不能只看
//! `user_version`**：这里按实际表/列/索引识别处于哪种组合，只补可证明缺失的对象，
//! 不扫描或改写历史值，也不把缺表的官方库认成本地空表。
//!
use rusqlite::Connection;

const V25_TOOL_IMAGES: &str = include_str!("../../src/server/db/schema_tool_images.sql");

pub(super) fn bridge_error(detail: &str) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(
        format!("分支 schema 不兼容：{detail}；请核对升级前备份，未重建或覆盖现有表").into(),
    )
}

/// 两个冲突列都必须是普通可写的 TEXT NOT NULL，且缺省值不同；不能把同名就当成兼容。
fn bridge_column(conn: &Connection, name: &str, default_sql: &str) -> rusqlite::Result<bool> {
    use rusqlite::OptionalExtension;
    let compatible: Option<bool> = conn.query_row(
        "SELECT upper(type) = 'TEXT' AND [notnull] = 1 AND pk = 0 AND hidden = 0 \
         AND dflt_value IS ?2 FROM pragma_table_xinfo('requests','main') WHERE name = ?1 COLLATE NOCASE",
        [name, default_sql], |r| r.get(0),
    ).optional()?;
    match compatible {
        Some(false) => Err(bridge_error(&format!(
            "requests.{name} 类型、约束或默认值不符"
        ))),
        other => Ok(other.is_some()),
    }
}

/// 用同一份官方 DDL 建一个只含两个空表的内存参照，不复制或打开用户库。比较它生成的
/// sqlite_schema（含 UNIQUE/FK、列默认值、索引目标及排序）。仅接受整组缺失或整组匹配；
/// 即使手改的 SQL 等价但不可证实，也停止而不是让 IF NOT EXISTS 掩盖部分缺失/同名冲突。
fn image_schema_present(conn: &Connection) -> rusqlite::Result<bool> {
    use rusqlite::OptionalExtension;
    let reference = Connection::open_in_memory()?;
    reference.execute_batch(V25_TOOL_IMAGES)?;
    let mut expected =
        reference.prepare("SELECT name, sql FROM main.sqlite_schema WHERE sql IS NOT NULL")?;
    let mut rows = expected.query([])?;
    let mut found =
        conn.prepare("SELECT sql FROM main.sqlite_schema WHERE name = ?1 COLLATE NOCASE")?;
    let (mut present, mut missing) = (false, false);
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let sql: String = row.get(1)?;
        match found
            .query_row([name.as_str()], |r| r.get::<_, String>(0))
            .optional()?
        {
            None => missing = true,
            Some(actual) if actual.lines().eq(sql.lines()) => present = true,
            Some(_) => return Err(bridge_error(&format!("图像任务对象 {name} 定义不符"))),
        }
    }
    if present && missing {
        return Err(bridge_error("图像任务表或索引不完整"));
    }
    Ok(present)
}

/// 必须在调用者事务中运行。24: 本地只有积分来源，官方只有客户端证据；25: 本地
/// 有两列却没有官方图片表。官方 26 及之后版本 也可能没有自定义来源列。只补可证明缺失的
/// 对象；不扫描/修改历史值，不把缺表的官方库认作本地空表。
pub(super) fn align_fork_schema(conn: &Connection, from: i64) -> rusqlite::Result<()> {
    // 两条谱系的 v23 均已具备这些表与列。只查元数据/编译查询，更不按明细重算日报。
    let base_ok: bool = conn.query_row(
        "SELECT (SELECT count(*) FROM pragma_table_list WHERE schema='main' AND type='table' \
                 AND name IN ('kv','accounts','requests','request_daily')) = 4 AND EXISTS(SELECT 1 FROM \
                 pragma_table_xinfo('requests','main') WHERE name='credit' AND upper(type)='REAL' \
                 AND [notnull]=0 AND dflt_value IS NULL AND hidden=0 AND pk=0)",
        [],
        |r| r.get(0),
    )?;
    if !base_ok {
        return Err(bridge_error(
            "基础表缺失，或 requests.credit 不是无默认值的可空 REAL 列",
        ));
    }
    conn.prepare(
        "SELECT r.credit, d.date, d.requests, d.successful, d.tokens, d.cache_hit_tokens, \
                  d.cache_input_tokens, d.model_tokens, d.provider_stats, d.account_stats, \
                  d.client_stats, d.api_key_stats, d.source_stats_version, \
                  a.id, a.provider, a.data, k.key, k.value \
                  FROM main.requests r, main.request_daily d, main.accounts a, main.kv k LIMIT 0",
    )?;
    // 版本号本身不能证明中间 DDL 已执行。探针只编译，不读业务行；v36 没有结构动作。
    for &(v, sql) in &[
        (26, "SELECT r.heartbeat_at,i.position FROM maintenance_runs r,maintenance_items i LIMIT 0"),
        (27, "SELECT s.content_hash,t.sandbox FROM coding_submissions s,coding_thread_settings t LIMIT 0"),
        (28, "SELECT m.last_used_at,b.before_row_id FROM model_usage_recency m,model_usage_recency_backfill b LIMIT 0"),
        (29, "SELECT query_config,query_request_id FROM account_usage_records LIMIT 0"),
        (30, "SELECT diagnostics FROM account_usage_records LIMIT 0"),
        (31, "SELECT row_id FROM checkin_records INDEXED BY idx_checkin_records_ts_rowid LIMIT 0"),
        (32, "SELECT r.cache_creation_tokens,r.cache_creation_1h_tokens,r.cost_usd,d.cost_usd,d.unpriced_requests FROM requests r,request_daily d LIMIT 0"),
        (33, "SELECT p.script_body,j.plugin_id,r.job_id FROM task_plugins p,task_jobs j,task_job_runs r LIMIT 0"),
        (34, "SELECT privacy_hits FROM requests LIMIT 0"),
        (35, "SELECT r.origin,l.root_kind,f.last_step_idx FROM requests r,local_direct_refs l,local_direct_files f LIMIT 0"),
        (37, "SELECT client_protocol,upstream_protocol FROM requests LIMIT 0"),
        (38, "SELECT key_id,ts,tokens,requests FROM api_key_usage_events INDEXED BY idx_api_key_usage_events_key_ts LIMIT 0"),
    ] {
        if from >= v {
            conn.prepare(sql).map_err(|e| {
                bridge_error(&format!("版本号 {from} 缺少 v{v} 结构：{e}"))
            })?;
        }
    }
    let credit = bridge_column(conn, "credit_source", "''")?;
    let evidence = bridge_column(conn, "client_evidence", "'{}'")?;
    let images = image_schema_present(conn)?;
    let supported = match from {
        24 => (credit || evidence) && !images,
        25 => evidence && (images || credit),
        _ => evidence && images,
    };
    if !supported {
        return Err(bridge_error(&format!(
            "user_version={from} 与积分来源、客户端证据、图片表的组合不符"
        )));
    }
    if !credit {
        conn.execute_batch(
            "ALTER TABLE main.requests ADD COLUMN credit_source TEXT NOT NULL DEFAULT '';",
        )?;
    }
    if !evidence {
        conn.execute_batch(include_str!("../../src/server/db/schema_client_identification.sql"))?;
    }
    if !images {
        conn.execute_batch(V25_TOOL_IMAGES)?;
    }
    Ok(())
}

pub(super) fn align_current(conn: &Connection, current: i64) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    check_upgrade_start(&tx, current)?;
    align_fork_schema(&tx, current)?;
    tx.commit()
}

pub(super) fn before_step(conn: &Connection, current: i64, version: i64) -> rusqlite::Result<()> {
    check_upgrade_start(conn, version - 1)?;
    if version == current + 1 && current >= 25 {
        align_fork_schema(conn, current)?;
    }
    if version == 35 {
        let premature: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM main.sqlite_schema \
            WHERE name COLLATE NOCASE IN ('local_direct_refs','local_direct_files','idx_requests_origin_ts', \
            'idx_local_direct_refs_agent_ts','idx_local_direct_refs_conv','idx_local_direct_files_agent'))", [], |r| r.get(0))?;
        if premature {
            return Err(bridge_error(
                "v35 前已存在本机采集表/索引，不能判断日报来源",
            ));
        }
    }
    Ok(())
}

pub(super) fn after_step(conn: &Connection, mut version: i64) -> rusqlite::Result<i64> {
    if version == 35 {
        // 刚加的 origin 默认为 gateway，采集表刚建且为空；v36 没有需要修的明细。
        // 不让它合并更早同名的日报项，也不提交一个会被重试误判为运行过的 v35。
        // 真正从 v35 启动会直接走官方 v36（含明细和日报），不经此分支。
        version = 36;
    }
    if version == super::SCHEMA_VERSION {
        // IF NOT EXISTS 可能掩盖同名旧对象：不可先提交最终版本、等下次开库才报错。
        align_fork_schema(conn, version)?;
    }
    Ok(version)
}

/// 锁定事务读快照后再核对起点，避免将另一进程已推进的版本号写回旧值。
pub(super) fn check_upgrade_start(conn: &Connection, expected: i64) -> rusqlite::Result<()> {
    let actual: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if actual != expected {
        return Err(bridge_error(&format!(
            "并发迁移改变了 user_version（预期 {expected}，实际 {actual}），请重新打开"
        )));
    }
    Ok(())
}

#[cfg(test)]
#[path = "bridge_tests.rs"]
mod tests;
