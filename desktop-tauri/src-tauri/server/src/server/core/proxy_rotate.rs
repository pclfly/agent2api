//! 账号出网代理轮询，候选来自手动地址与 EasyClash 端点。
//! 游标按账号存于进程内；展示只读取候选，不推进游标。
//! 刚失败过的候选会进入短暂冷却（见 `cool_last`），避免「换一条」又换回刚坏的。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::server::core::proxies::ResolvedProxy;
// 条目的「有效启用」（来源侧启用 ∧ 非本地禁用）直接复用池的判定，不再另写一份
// —— 只读 `enabled` 的判据会让「在「网络代理」页关掉的节点照样被轮询选中」：
// 用户按下开关却看不出任何效果，且每次选中都解析失败再顺延。
use crate::server::core::proxy_pool::is_enabled;

/// 指定轮询时**配置里最多留多少条 id**：与 `core::proxies` 的归一上限同源
/// （两处都写 64 会被改歪一处，所以只在这里定义，归一那边引用它）。
pub const MAX_IDS: usize = 64;

/// 轮询游标表的大小上限（超出时整表清空）。
///
/// 键是账号 id，正常规模在几十个以内 —— 这个上限只防「账号被反复重建」这类
/// 病态增长（每条记录一个新 id）。清空是安全的：游标只是一段进度，丢了从头转。
const MAX_CURSORS: usize = 512;

/// 账号 id → 下一次从第几个候选开始（进程级，见模块头）
static CURSORS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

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

fn is_cooled(id: &str) -> bool {
    let mut guard = lock_cooldowns();
    let Some(map) = guard.as_mut() else { return false };
    let now = Instant::now();
    map.retain(|_, until| *until > now);
    map.contains_key(id)
}

fn remember_pick(key: &str, id: &str) {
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

fn lock_cursors() -> std::sync::MutexGuard<'static, Option<HashMap<String, u64>>> {
    match CURSORS.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 取号：返回本次从候选列表的第几位开始，并把游标推到下一位。
///
/// `len` 必须非 0（调用方已挡）；条目数变化时取模自然收敛到新列表长度。
///
/// 首次取号的起点按**账号 id** 散列（见 [`seed_of`]）：所有账号都从 0 开始的话，
/// 每条账号的主用节点会是同一条，多账号同时跑就把压力压在同一个出口上。
fn take_cursor(key: &str, len: usize) -> usize {
    let mut guard = lock_cursors();
    let cursors = guard.get_or_insert_with(HashMap::new);
    if cursors.len() >= MAX_CURSORS && !cursors.contains_key(key) {
        cursors.clear();
    }
    let entry = cursors.entry(key.to_string()).or_insert_with(|| slot_of(key));
    let start = (*entry as usize) % len;
    *entry = entry.wrapping_add(1);
    start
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
fn slot_of(key: &str) -> u64 {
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

// ─── 配置读取 ───────────────────────────────────────────────

/// `all` 的读法：缺键 / null 当**真**。
///
/// 与写入侧（归一恒写显式布尔）配起来，「缺键」只可能来自手工改库；那时按
/// 「全部」解释比按「一条都不轮」解释安全 —— 前者是这条配置的默认语义，
/// 后者会让转发直接回退直连。
fn is_all(config: &Value) -> bool {
    match config.get("all") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(flag)) => *flag,
        // 脏值（字符串 / 数字）按「不是 false 即为真」的 JS 口径：只认显式 false
        Some(_) => true,
    }
}

/// 配置里显式列出的 id（`all: false` 那一支；去空、去重、保序、截断到 [`MAX_IDS`]）
fn configured_ids(config: &Value) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let Some(items) = config.get("proxyIds").and_then(Value::as_array) else {
        return ids;
    };
    for item in items {
        let Some(text) = item.as_str() else { continue };
        let id = text.trim();
        if id.is_empty() || ids.iter().any(|existing| existing == id) {
            continue;
        }
        ids.push(id.to_string());
        if ids.len() >= MAX_IDS {
            break;
        }
    }
    ids
}

fn text_of(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn candidate_ids_from(config: &Value, items: &[Value]) -> Vec<String> {
    if !is_all(config) {
        return configured_ids(config);
    }
    items
        .iter()
        .filter(|item| is_enabled(item) && entry_ready(item).is_ok())
        .filter_map(|item| {
            let id = text_of(item, "id");
            if id.is_empty() { None } else { Some(id) }
        })
        .collect()
}

/// 轮询候选的条目 id（按配置取，见模块头）。
///
/// `all: true` → 池里**全部启用且就绪**条目（禁用或失联未就绪的条目不参与：
/// 失联的 EasyClash 代理没有可用端口，硬选中只会每次都解析失败再顺延，
/// 且会在代理页被误标成被全部轮询账号引用）。顺序即池的存储顺序（新加的在前）。
pub fn candidate_ids(config: &Value) -> Vec<String> {
    if !is_all(config) {
        return configured_ids(config);
    }
    let items = crate::server::core::proxy_pool::raw_items();
    candidate_ids_from(config, &items)
}

/// 条目的**廉价**可用性（不发网络）：用于展示摘要里的
/// 「可用 N 条」与全部轮询候选过滤。真正的取用判定在解析那一步（`proxy_pool::resolve_reference`）。
pub(crate) fn entry_ready(item: &Value) -> Result<(), String> {
    if item.get("source").and_then(Value::as_str) == Some("clash") {
        return match crate::server::core::proxy_pool::resolve_item(item) {
            Some(crate::server::core::proxies::ProxyResolution::Resolved(_)) => Ok(()),
            Some(crate::server::core::proxies::ProxyResolution::Failed(reason)) => Err(reason),
            None => Err("条目地址不完整".to_string()),
        };
    }
    let host = text_of(item, "host");
    let port = item.get("port").and_then(Value::as_u64).unwrap_or(0);
    if host.is_empty() || !(1..=65535).contains(&port) {
        return Err("条目地址不完整".to_string());
    }
    Ok(())
}

// ─── 取用 ───────────────────────────────────────────────────

/// 从 `start` 起绕一圈找第一条能解析的候选；一条都解析不出来时给出**第一条的
/// 原因**（它最有代表性：坏在哪，用户第一条就该看到那句话）+ 一句总起。
///
/// `ids` 由调用方算好传进来（候选要读一次池，一条请求只该读一次）。
fn pick_at(ids: &[String], start: usize, all: bool) -> Result<(String, ResolvedProxy), String> {
    if ids.is_empty() {
        return Err(if all {
            "轮询没有可用出口：「网络代理」页还没有启用的代理".to_string()
        } else {
            "轮询没有可用出口：账号设置里选中的代理都不在了（可能已被删除）".to_string()
        });
    }
    // 冷却中的候选排到后面：优先没用过的，全在冷却里时仍按原顺序挑一条
    // （宁可再试一次，也不让整条账号的出口全灭）。游标给的起点不变 ——
    // 冷却只调整优先级，不改变轮流的基础顺序。
    let ordered: Vec<&String> = (0..ids.len()).map(|offset| &ids[(start + offset) % ids.len()]).collect();
    let mut order: Vec<&String> = ordered.iter().copied().filter(|id| !is_cooled(id)).collect();
    order.extend(ordered.iter().copied().filter(|id| is_cooled(id)));
    let mut first_error: Option<String> = None;
    for id in order {
        match crate::server::core::proxy_pool::resolve_reference(id) {
            Ok(proxy) => return Ok((id.clone(), proxy)),
            Err(reason) => {
                if first_error.is_none() {
                    first_error = Some(reason);
                }
            }
        }
    }
    Err(format!(
        "轮询的出口都不可用：{}",
        first_error.unwrap_or_else(|| "没有可用的代理".to_string())
    ))
}

fn empty_all_error(items: &[Value]) -> String {
    let mut has_enabled = false;
    let mut first_reason: Option<String> = None;
    for item in items.iter().filter(|item| is_enabled(item)) {
        has_enabled = true;
        if first_reason.is_none() {
            if let Err(reason) = entry_ready(item) {
                first_reason = Some(reason);
            }
        }
    }
    if !has_enabled {
        return "轮询没有可用出口：「网络代理」页还没有启用的代理".to_string();
    }
    match first_reason {
        Some(reason) => format!("轮询没有可用出口：已启用的代理当前均不可用（{reason}）"),
        None => "轮询没有可用出口：已启用的代理当前均不可用（请检查「网络代理」页）".to_string(),
    }
}

fn resolve_rotate(config: &Value, key: Option<&str>) -> Result<(String, ResolvedProxy), String> {
    let all = is_all(config);
    let ids = if all {
        let items = crate::server::core::proxy_pool::raw_items();
        let ids = candidate_ids_from(config, &items);
        if ids.is_empty() {
            return Err(empty_all_error(&items));
        }
        ids
    } else {
        configured_ids(config)
    };
    let start = match key {
        Some(k) if !ids.is_empty() && !k.is_empty() => take_cursor(k, ids.len()),
        _ => 0,
    };
    pick_at(&ids, start, all)
}

/// 轮询取下一个出口（游标按 `key` 前进；`key` = 账号 id）。
///
/// `key` 为空串时退化为「第一条可用」：没有可归属的账号身份就谈不上轮询进度，
/// 此时确定性优先（同一个调用方每次拿到同一条，便于复现与排障）。
pub fn next(config: &Value, key: &str) -> Result<ResolvedProxy, String> {
    let (id, proxy) = resolve_rotate(config, Some(key))?;
    remember_pick(key, &id);
    Ok(proxy)
}

/// 不前进游标的静态解析：给**展示**与**非转发**链路用（描述账号代理、
/// 余额查询这类「一次调用不代表一次转发」的地方）。
///
/// 取第一条可用条目 —— 它回答的是「这条配置现在能不能用、大概走哪儿」，
/// 而不是「这次该走哪儿」。
pub fn first_usable(config: &Value) -> Result<ResolvedProxy, String> {
    resolve_rotate(config, None).map(|(_, proxy)| proxy)
}

// ─── 展示摘要（账号列表 / 日志文案用，不动游标）───────────────

/// 摘要读数：候选条数与其中可用的条数（判据见 [`entry_ready`]）
pub struct Summary {
    /// 是否「全部出口」档
    pub all: bool,
    /// 候选条数（all=false 时只数**还存在**的条目）
    pub total: usize,
    /// 其中看起来可用的条数（廉价判据，见 [`entry_ready`]）
    pub usable: usize,
    /// 一条候选都不可用时的原因（可用时为 None）
    pub error: Option<String>,
}

/// 算一份摘要（读一次池，不做网络请求）。
pub fn summary(config: &Value) -> Summary {
    let items = crate::server::core::proxy_pool::raw_items();
    summary_from(config, &items)
}

/// 展示用的「主用 / 备用」读数（`(条目 id, 名称)`）。
///
/// 只回答「现在大概会走哪两条」，不推进游标、不发网络、不开监听：
/// 真转发时的取用仍走 [`next`]（那里才动游标与冷却）。
pub struct Peek {
    pub current: Option<(String, String)>,
    pub standby: Option<(String, String)>,
}

pub fn peek_for(config: &Value, key: Option<&str>) -> Peek {
    let items = crate::server::core::proxy_pool::raw_items();
    let ids = candidate_ids_from(config, &items);
    let name_of = |id: &String| {
        items
            .iter()
            .find(|item| text_of(item, "id") == *id)
            .map(|item| {
                let name = text_of(item, "name");
                if name.is_empty() { id.clone() } else { name }
            })
            .unwrap_or_else(|| id.clone())
    };
    // 只按廉价可用性筛（不解引用、不发网络）；冷却排序在轮转之后做，
    // 与 `pick_at` 同一优先级口径，否则展示会说「主用 A」而实际取到 B。
    let usable: Vec<(String, String)> = ids
        .iter()
        .filter(|id| {
            items
                .iter()
                .find(|item| text_of(item, "id") == **id)
                .is_some_and(|item| is_enabled(item) && entry_ready(item).is_ok())
        })
        .map(|id| (id.clone(), name_of(id)))
        .collect();
    if usable.is_empty() {
        return Peek { current: None, standby: None };
    }
    // 起点按账号错开：这是「多账号的主用节点不该挤在同一条」的唯一来源。
    let start = key.map(|key| peek_cursor(key, usable.len())).unwrap_or(0);
    let rotated: Vec<(String, String)> = (0..usable.len())
        .map(|offset| usable[(start + offset) % usable.len()].clone())
        .collect();
    // 冷却中的往后放（与 `pick_at` 同一口径），但彼此保持轮转顺序。
    let mut ready: Vec<(String, String)> = rotated.iter().filter(|(id, _)| !is_cooled(id)).cloned().collect();
    ready.extend(rotated.iter().filter(|(id, _)| is_cooled(id)).cloned());
    let mut iter = ready.into_iter();
    let current = iter.next();
    let standby = iter.next();
    Peek { current, standby }
}

fn summary_from(config: &Value, items: &[Value]) -> Summary {
    let all = is_all(config);
    let mut total = 0usize;
    let mut usable = 0usize;
    let mut has_enabled = false;
    if all {
        for item in items.iter().filter(|item| is_enabled(item)) {
            has_enabled = true;
            if entry_ready(item).is_ok() && !text_of(item, "id").is_empty() {
                total += 1;
                usable += 1;
            }
        }
    } else {
        for id in configured_ids(config) {
            if let Some(item) = items
                .iter()
                .find(|item| text_of(item, "id") == id)
            {
                total += 1;
                if is_enabled(item) && entry_ready(item).is_ok() {
                    usable += 1;
                }
            }
        }
    }
    let error = if total == 0 {
        Some(if all {
            if has_enabled {
                "轮询里的代理都不可用（已禁用或未就绪）".to_string()
            } else {
                "「网络代理」页还没有启用的代理".to_string()
            }
        } else {
            "轮询里选中的代理都不在了（可能已被删除）".to_string()
        })
    } else if usable == 0 {
        Some("轮询里的代理都不可用（已禁用或未就绪）".to_string())
    } else {
        None
    };
    Summary { all, total, usable, error }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 冷却表是进程级全局：并行跑的单测会互相影响，涉及它的用例先拿这把锁
    /// （并在进出时清空），其余用例不受影响。
    static COOLDOWN_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn manual_item(id: &str, enabled: bool) -> Value {        json!({
            "id": id,
            "name": id,
            "source": "manual",
            "protocol": "http",
            "host": "127.0.0.1",
            "port": 7890,
            "enabled": enabled,
        })
    }

    fn broken_clash_item(id: &str) -> Value {
        json!({
            "id": id,
            "name": "Broken Clash",
            "source": "clash",
            "listenerUid": "__missing_listener_for_rotate_test__",
            "enabled": true,
        })
    }

    #[test]
    fn cooldown_demotes_candidate_and_clear_releases_it() {
        let _guard = COOLDOWN_TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        clear_cooldowns();
        let items = vec![manual_item("px_a", true), manual_item("px_b", true)];
        let cfg = json!({ "source": "rotate", "all": true });
        let ids = candidate_ids_from(&cfg, &items);
        assert_eq!(ids.len(), 2);

        // 冷却 px_b 后，取用顺序把 px_a 排在前面
        cool("px_b", COOLDOWN_TTL);
        assert!(is_cooled("px_b"));
        assert!(!is_cooled("px_a"));

        // peek 的排序口径：未冷却的当主用、冷却的当备用
        let mut usable: Vec<(String, String)> = ids.iter().map(|id| (id.clone(), id.clone())).collect();
        usable.sort_by_key(|(id, _)| is_cooled(id));
        assert_eq!(usable[0].0, "px_a");
        assert_eq!(usable[1].0, "px_b");

        assert!(clear_cooldowns() >= 1);
        assert!(!is_cooled("px_b"));
        assert_eq!(cooled_count(), 0);
    }

    #[test]
    fn cool_last_cools_the_candidate_remembered_for_that_account() {
        let _guard = COOLDOWN_TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        clear_cooldowns();
        remember_pick("account-1", "px_b");
        assert_eq!(cool_last("account-1").as_deref(), Some("px_b"));
        assert!(is_cooled("px_b"));
        assert_eq!(cool_last("account-unknown"), None);
        clear_cooldowns();
    }
    #[test]
    fn rotate_cursors_start_staggered_per_account() {
        let _guard = COOLDOWN_TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        // 八个账号、八条候选：起点必须两两不同（同一条主用会被多个账号挤爆）。
        let names: Vec<String> = (0..8).map(|index| format!("stagger-{index}")).collect();
        let starts: Vec<usize> = names.iter().map(|name| peek_cursor(name, 8)).collect();
        let unique: std::collections::HashSet<usize> = starts.iter().copied().collect();
        assert_eq!(unique.len(), starts.len(), "起点应两两不同：{starts:?}");
        // 展示读数稳定（不推进）。
        assert_eq!(peek_cursor(&names[3], 8), starts[3]);
        // 实际取号从同一槽位出发，并且逐次前进。
        let first = take_cursor(&names[3], 8);
        assert_eq!(first, starts[3]);
        assert_eq!(take_cursor(&names[3], 8), (first + 1) % 8);
    }

    #[test]
    fn rotate_all_excludes_unready_entries_while_explicit_keeps_them() {
        let items = vec![
            manual_item("px_ok", true),
            manual_item("px_off", false),
            broken_clash_item("px_broken_clash"),
        ];

        let all_cfg = json!({ "source": "rotate", "all": true });
        assert_eq!(candidate_ids_from(&all_cfg, &items), vec!["px_ok"]);
        let all_summary = summary_from(&all_cfg, &items);
        assert_eq!(all_summary.total, 1);
        assert_eq!(all_summary.usable, 1);
        assert_eq!(all_summary.error, None);

        let only_broken = vec![broken_clash_item("px_broken_clash")];
        assert!(candidate_ids_from(&all_cfg, &only_broken).is_empty());
        let broken_summary = summary_from(&all_cfg, &only_broken);
        assert_eq!(broken_summary.total, 0);
        assert_eq!(broken_summary.usable, 0);
        assert_eq!(
            broken_summary.error.as_deref(),
            Some("轮询里的代理都不可用（已禁用或未就绪）")
        );
        assert!(empty_all_error(&only_broken).contains("已启用的代理当前均不可用"));

        let empty_summary = summary_from(&all_cfg, &[]);
        assert_eq!(
            empty_summary.error.as_deref(),
            Some("「网络代理」页还没有启用的代理")
        );
        assert!(empty_all_error(&[]).contains("还没有启用的代理"));

        let explicit_cfg = json!({
            "source": "rotate",
            "all": false,
            "proxyIds": ["px_broken_clash"],
        });
        assert_eq!(candidate_ids_from(&explicit_cfg, &items), vec!["px_broken_clash"]);
        let explicit_summary = summary_from(&explicit_cfg, &items);
        assert_eq!(explicit_summary.total, 1);
        assert_eq!(explicit_summary.usable, 0);
        assert!(explicit_summary.error.is_some());
    }
}
