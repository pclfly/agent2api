use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::{lock_cursors, summarize, text_of, Summary, MAX_CURSORS};
use crate::server::core::proxy_pool;

/// 轮询候选的冷却到期时刻（候选条目 id → 到期即时）。
///
/// 语义与旧版一致：429 换出口后，刚用过的那条冷却一段时间，免得
/// 「换一条」立刻又换回刚坏的；只影响轮询选路，不改条目启用也不动账号限额。
const COOLDOWN_TTL: Duration = Duration::from_secs(10 * 60);
const MAX_COOLDOWNS: usize = 512;
static COOLDOWNS: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);

/// 账号 id → 最近一次轮询选中的候选条目 id（冷却时用它指认「刚失败的那条」）
static LAST_PICK: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

fn lock_cooldowns() -> std::sync::MutexGuard<'static, Option<HashMap<String, Instant>>> {
    match COOLDOWNS.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn lock_last_pick() -> std::sync::MutexGuard<'static, Option<HashMap<String, String>>> {
    match LAST_PICK.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 让一条候选进入冷却（条目 id）。已冷却的取更晚的到期时刻。
pub fn cool(id: &str, ttl: Duration) {
    if id.is_empty() {
        return;
    }
    let mut guard = lock_cooldowns();
    let map = guard.get_or_insert_with(HashMap::new);
    let until = Instant::now() + ttl;
    let entry = map.entry(id.to_string()).or_insert(until);
    if until > *entry {
        *entry = until;
    }
    if map.len() > MAX_COOLDOWNS {
        let now = Instant::now();
        map.retain(|_, until| *until > now);
    }
}

/// 冷却账号最近一次轮询选中的候选（429 换出口时调用）。
///
/// 返回被冷却的条目 id；账号还没轮询过或记录已失效时返回 `None`。
pub fn cool_last(key: &str) -> Option<String> {
    if key.is_empty() {
        return None;
    }
    let id = lock_last_pick()
        .as_ref()
        .and_then(|map| map.get(key).cloned())?;
    cool(&id, COOLDOWN_TTL);
    Some(id)
}

/// 清空全部本地轮询候选冷却，返回清掉的记录数。
///
/// 只动冷却表：不启用已禁用节点、不清账号限额、不打断在途请求。
pub fn clear_cooldowns() -> usize {
    let mut guard = lock_cooldowns();
    let cleared = guard.as_ref().map(HashMap::len).unwrap_or(0);
    if let Some(map) = guard.as_mut() {
        map.clear();
    }
    cleared
}

/// 冷却中的条目数（先把已到期的清掉，展示与清除都读这个口径）。
pub fn cooled_count() -> usize {
    let mut guard = lock_cooldowns();
    let Some(map) = guard.as_mut() else { return 0 };
    let now = Instant::now();
    map.retain(|_, until| *until > now);
    map.len()
}

#[cfg(test)]
fn is_cooled(id: &str) -> bool {
    let mut guard = lock_cooldowns();
    let Some(map) = guard.as_mut() else {
        return false;
    };
    let now = Instant::now();
    map.retain(|_, until| *until > now);
    map.contains_key(id)
}

pub(super) fn remember_pick(key: &str, id: &str) {
    if key.is_empty() || id.is_empty() {
        return;
    }
    let mut guard = lock_last_pick();
    let map = guard.get_or_insert_with(HashMap::new);
    if map.len() >= MAX_CURSORS && !map.contains_key(key) {
        map.clear();
    }
    map.insert(key.to_string(), id.to_string());
}

/// 展示用的游标读数：**不推进**。没有游标的账号用它的分配槽位，
/// 所以列表里的「主用 / 备用」与实际第一次取号一致。
fn peek_cursor(key: &str, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let start = {
        let guard = lock_cursors();
        guard
            .as_ref()
            .and_then(|cursors| cursors.get(key).copied())
            .unwrap_or_else(|| slot_of(key))
    };
    (start as usize) % len
}

/// 账号 → 起始槽位（首次出现时按**到达顺序**分配 0、1、2…）。
///
/// ── 为什么不用散列 ──────────────────────────────────────────
/// 散列会让两个账号有 1/N 的概率撞到同一个起点；节点少的池子里「所有账号
/// 主用同一条」的观感又回来了。顺序分配保证前 N 个账号一定错开，而账号列表
/// 的顺序（优先级）是稳定的，所以重启后同一批账号拿到的槽位也一致。
///
/// 槽位只在内存里：它只决定「从哪条开始轮」，丢了最多是重新分配一次。
pub(super) fn slot_of(key: &str) -> u64 {
    static SLOTS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);
    static NEXT_SLOT: AtomicU64 = AtomicU64::new(0);
    let mut guard = match SLOTS.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let map = guard.get_or_insert_with(HashMap::new);
    if map.len() >= MAX_CURSORS && !map.contains_key(key) {
        map.clear();
    }
    if let Some(slot) = map.get(key) {
        return *slot;
    }
    let slot = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
    map.insert(key.to_string(), slot);
    slot
}

pub(super) fn ordered(ids: &[String], start: usize) -> Vec<&String> {
    let mut guard = lock_cooldowns();
    let now = Instant::now();
    if let Some(map) = guard.as_mut() {
        map.retain(|_, until| *until > now);
    }
    let (mut ready, cooling): (Vec<_>, Vec<_>) = ids[start..]
        .iter()
        .chain(&ids[..start])
        .partition(|id| !guard.as_ref().is_some_and(|map| map.contains_key(*id)));
    ready.extend(cooling);
    ready
}

pub(crate) struct Preview {
    pub current: Value,
    pub standby: Value,
    pub cooled: usize,
}

pub struct Peek {
    pub current: Option<(String, String)>,
    pub standby: Option<(String, String)>,
}

tokio::task_local! {
    static PREVIEW_KEY: String;
}

// 只在一次同步投影内提供账号标识；嵌套返回时恢复外层标识，不影响转发游标。
pub(crate) fn with_preview_key<T>(key: &str, project: impl FnOnce() -> T) -> T {
    PREVIEW_KEY.sync_scope(key.to_owned(), project)
}

fn peek_from(config: &Value, key: Option<&str>, items: &[Value]) -> (Summary, Peek) {
    let mut ids = Vec::new();
    let mut names = HashMap::new();
    let summary = summarize(config, items, |item| {
        let id = text_of(item, "id");
        let name = text_of(item, "name");
        if !name.is_empty() {
            names.insert(id.clone(), name);
        }
        ids.push(id);
    });
    let start = key.map(|id| peek_cursor(id, ids.len())).unwrap_or(0);
    let mut nodes = ordered(&ids, start)
        .into_iter()
        .map(|id| (id.clone(), names.remove(id).unwrap_or_else(|| id.clone())));
    (
        summary,
        Peek {
            current: nodes.next(),
            standby: nodes.next(),
        },
    )
}

pub fn peek_for(config: &Value, key: Option<&str>) -> Peek {
    peek_from(config, key, &proxy_pool::raw_items()).1
}

fn preview(config: &Value, key: Option<&str>, items: &[Value]) -> (Summary, Preview) {
    let (summary, peek) = peek_from(config, key, items);
    let node = |pair: Option<(String, String)>| match pair {
        Some((id, name)) => json!({"id": id, "name": name}),
        None => Value::Null,
    };
    (
        summary,
        Preview {
            current: node(peek.current),
            standby: node(peek.standby),
            cooled: cooled_count(),
        },
    )
}

pub(crate) fn summary_with_preview(config: &Value) -> (Summary, Preview) {
    let items = proxy_pool::raw_items();
    PREVIEW_KEY
        .try_with(|key| preview(config, Some(key), &items))
        .unwrap_or_else(|_| preview(config, None, &items))
}

#[cfg(test)]
#[path = "rotation_tests.rs"]
mod tests;
