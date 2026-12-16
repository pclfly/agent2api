use super::super::{candidate_ids_from, take_cursor};
use super::*;

/// 冷却表是进程级全局：并行跑的单测会互相影响，涉及它的用例先拿这把锁
/// （并在进出时清空），其余用例不受影响。
static COOLDOWN_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn cooldown_demotes_candidate_and_clear_releases_it() {
    let _guard = COOLDOWN_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    clear_cooldowns();
    let items = ["px_a", "px_b", "px_c"].map(|id| {
        json!({
            "id":id, "name":id, "source":"manual", "host":"127.0.0.1", "port":7890, "enabled":true,
        })
    });
    let cfg = json!({ "source": "rotate", "all": true });
    let ids = candidate_ids_from(&cfg, &items);
    let key = "preview-account";
    let start = peek_cursor(key, ids.len());
    cool(&ids[start], COOLDOWN_TTL);
    let view = preview(&cfg, Some(key), &items).1;
    assert_eq!(view.current["id"], ids[(start + 1) % 3]);
    assert_eq!(view.standby["id"], ids[(start + 2) % 3]);
    assert_eq!(peek_cursor(key, 3), start);
    for id in &ids {
        cool(id, COOLDOWN_TTL);
    }
    let all_cooled = preview(&cfg, Some(key), &items).1;
    assert_eq!(all_cooled.current["id"], ids[start]);
    assert_eq!(all_cooled.standby["id"], ids[(start + 1) % 3]);
    assert!(clear_cooldowns() >= 1);
    assert!(!is_cooled("px_b"));
    assert_eq!(cooled_count(), 0);
}

#[test]
fn explicit_preview_uses_only_configured_ready_entries_in_order() {
    let _guard = COOLDOWN_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let items = ["a", "b", "c", "d"].map(|id| {
        json!({
            "id":id, "source":"manual", "host":"127.0.0.1", "port":7890, "enabled":id != "c",
        })
    });
    let config = json!({"source":"rotate", "all":false, "proxyIds":["b","missing","c","a"]});
    let left = preview(&config, Some("fixed-1"), &items).1;
    let right = preview(&config, Some("fixed-2"), &items).1;
    assert_ne!(left.current, right.current);
    assert_eq!(left.current, right.standby);
    assert_eq!(left.standby, right.current);
    assert_eq!(
        left.current,
        preview(&config, Some("fixed-1"), &items).1.current
    );
    let first = preview(&config, None, &items).1;
    assert_eq!(first.current["id"], "b");
    assert_eq!(first.standby["id"], "a");
}

#[test]
fn cool_last_cools_the_candidate_remembered_for_that_account() {
    let _guard = COOLDOWN_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    clear_cooldowns();
    remember_pick("account-1", "px_b");
    assert_eq!(cool_last("account-1").as_deref(), Some("px_b"));
    assert!(is_cooled("px_b"));
    assert_eq!(cool_last("account-unknown"), None);
    clear_cooldowns();
}
#[test]
fn rotate_cursors_start_staggered_per_account() {
    let _guard = COOLDOWN_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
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
