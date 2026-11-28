use super::*;
use crate::server::core::upstream::usage::RequestTelemetry;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

async fn mock_upstream(
    status: u16,
    content_type: &'static str,
    body: &'static str,
) -> (
    TransportRequest,
    Arc<AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let app = axum::Router::new().route(
        "/messages",
        axum::routing::post(move || {
            count.fetch_add(1, Ordering::SeqCst);
            async move {
                (
                    axum::http::StatusCode::from_u16(status).unwrap(),
                    [(axum::http::header::CONTENT_TYPE, content_type)],
                    body,
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/messages", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (
        TransportRequest {
            url,
            headers: vec![("Content-Type".into(), "application/json".into())],
            payload: r#"{"stream":true}"#.into(),
            proxy: None,
            // 测试替身按默认能力位（false = 直连），与生产里不带这一步的家同款
            system_proxy_when_unset: false,
            // 测试不走两跳（前置跳的存在性由 `validate_account_route` 管）
            front_proxy: None,
            prepared_route: None,
            accept_invalid_certs: false,
        },
        hits,
        task,
    )
}

// ── ZCode 的响应判定与错误分类（测试随实现搬到插件）────────────────────────
//
// 这里原有五条用例钉的是 ZCode 适配器的两件事：
//   · `is_error_response`：HTTP 200 + `application/json` 是**业务拒绝**而不是
//     SSE 正文（`1005 exceed quota limit` 走 200 回来），网关必须先读错误体；
//   · `classify_error`：401 → TokenExpired、429 / 业务码 1005 → QuotaLimited。
//
// 这两条判据都跟着 ZCode 的实现搬到 `agent2api-providers` 了，因此用例也一起
// 搬走 —— 留在网关只会编译不过（`ZCODE_ADAPTER` 已不存在）。插件侧的同名用例
// 在 `zcode::mod` 的 `classify` 附近。
//
// 顺带说明**为什么这段注释留着**：`provider_loop` 的「HTTP 200 也可能是错误」
// 与「401/429 各自的动作」这两条**编排层**语义没有变，下面几条用例
// （会话式路径的限额记账）仍在验证它们。

// ── 会话式路径的限额记账（`mark_conversation_limited`）──────────────────────
//
// 这四条钉的是同一处缺陷：改造前该分支内联调用 `rotate::mark_account_limited`，
// `reset_at` 实参写死 `None` ⇒ 适配器算好的恢复时刻被丢在函数参数上，存储层落到
// 「缺失即 10 分钟」的兜底冷却（`account_store::store_admin::mark_rate_limited`）。
// 症状不是报错，而是**同一个已耗尽的账号按兜底常量的节拍被反复重新撞**：CodeArts
// 的福利日池要到第二天零点才有额度，生产实测两小时内白撞 8 次（每次 0.2–0.3 秒、
// 被拒不计费、整条请求仍 200 —— 只看响应看不出来）。
//
// 因此在改前的代码上第 1、4 条必红；第 2、3 条是「修复没有过头」的对照组。

static TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

/// 临时库目录，Drop 时删除。
///
/// 刻意不在建库前删了事：文件名带 pid，下一轮 pid 变了就永远删不到（曾在一台机器上
/// 攒出几百份）。调用方按 `let (_dir, service, id) = temp_service();` 接 —— 局部变量
/// 逆序析构，先关库再删目录。
struct TempDbDir(std::path::PathBuf);

impl Drop for TempDbDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 一份临时库 + 挂在其上的 [`UpstreamService`] + 里面唯一那条账号的 id。
///
/// 不发任何网络请求：记账与读回都只碰存储层，与转发选路用的是同一份读写口径。
fn temp_service() -> (TempDbDir, UpstreamService, String) {
    use crate::server::core::account_store::AccountStore;
    use crate::server::core::auth::AuthService;
    use crate::server::db::Db;

    let seq = TEMP_SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("pl-quota-{}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = AccountStore::with_db(Some(Db::open(&dir.join("agent2api.db")).expect("临时库应当能建起来")));
    let saved = store
        .add_account(
            &json!({"auth": {"accessToken": "at"}, "account": {"uid": "quota-1"}}),
            None,
            None,
        )
        .expect("临时账号应当能建起来");
    let id = saved["id"].as_str().expect("公开形态应带 id").to_string();
    let service = UpstreamService::new(store.clone(), AuthService::for_store(store));
    (TempDbDir(dir), service, id)
}

/// 本家分类结果 → 记账名单（只取本次这一个键，绕开目录缓存的全局态）。
fn single(name: &str) -> Vec<String> {
    vec![name.to_string()]
}

#[test]
fn stateful_quota_bookkeeping_keeps_the_adapter_reset_at() {
    let (_dir, service, id) = temp_service();
    let now = logging::now_ms();
    // 可辨恢复时刻：3 小时后。刻意与 10 分钟兜底不同量级 —— 改前这里落的是
    // now+600000，等值断言必红；而文案里没有任何日期形态，兜底的第二次机会
    // （`errors::parse_quota_reset_at`）也救不出这个值，差异只能来自透传。
    let reset_at = now + 3 * 60 * 60 * 1000;
    let class = UpstreamErrorClass::QuotaLimited {
        reset_at: Some(reset_at),
        message: "上游返回 403: insufficient quota".to_string(),
        upstream_code: Some(4291200),
        status: 403,
    };
    // 整组（福利池按账号记账）与单键走的是同一个循环，这里给两个名字覆盖循环体
    let group = vec!["m-benefit-a".to_string(), "m-benefit-b".to_string()];
    mark_conversation_limited(&service, &id, &group, &class, "上游返回 403: insufficient quota");
    for name in &group {
        let stored = rotate::account_limit_reset_at(&service, &id, name);
        assert_eq!(stored, reset_at, "{name} 的 resetAt 应当是适配器给的恢复时刻");
        let minutes = (stored - now) / 60_000;
        assert!(
            (stored - (now + 10 * 60 * 1000)).abs() > 60_000,
            "{name} 落到了 10 分钟兜底冷却：{minutes} 分钟"
        );
    }
    // 同一份分类里的另两个字段也照原样落地（写死 None 的那版同样丢掉过它们吗 ——
    // 没有，但这里是唯一一处能一次钉住「记账四元组一致」的地方）
    let limits = {
        let snapshot = service.store.list_accounts();
        snapshot["accounts"].as_array().unwrap()[0]["rateLimits"].clone()
    };
    assert_eq!(limits["m-benefit-a"]["status"], json!(403));
    assert_eq!(limits["m-benefit-a"]["code"], json!(4291200));
}

#[test]
fn stateful_quota_bookkeeping_falls_back_when_adapter_gives_no_reset_at() {
    let (_dir, service, id) = temp_service();
    let now = logging::now_ms();
    // 429 是分钟级限流，CodeArts 的 classify 那边就给 None（给它零点会把一个只是
    // 暂时繁忙的账号打死一整天）—— 兜底冷却是它应得的行为，修复不许把它抹掉。
    // 文案取无日期形态：解析兜底（`parse_quota_reset_at`）也救不出时刻。
    let message = "上游返回 429: too many requests";
    let class = UpstreamErrorClass::QuotaLimited {
        reset_at: None,
        message: message.to_string(),
        upstream_code: None,
        status: 429,
    };
    mark_conversation_limited(&service, &id, &single("m-429"), &class, message);
    let stored = rotate::account_limit_reset_at(&service, &id, "m-429");
    let seconds = (stored - now) / 1000;
    assert!(
        stored > now + 9 * 60 * 1000 && stored <= now + 11 * 60 * 1000,
        "无恢复时刻时应落 10 分钟兜底，实际 {seconds} 秒"
    );
}

#[test]
fn stateful_quota_bookkeeping_ignores_non_quota_classes() {
    let (_dir, service, id) = temp_service();
    // 对照组：调用方的 `if let` 已经拦下非 QuotaLimited，函数自己也不该动手 ——
    // 内容闸门/权限那一类失败本来就不该罚账号（冷却一整天尤其不能给它们）
    let message = "上游返回 403: permission denied";
    let class = UpstreamErrorClass::Fatal {
        status: 403,
        message: message.to_string(),
        upstream_code: None,
    };
    mark_conversation_limited(&service, &id, &single("m-fatal"), &class, message);
    assert_eq!(rotate::account_limit_reset_at(&service, &id, "m-fatal"), 0, "非限额分类不该落冷却");
}

/// ── 这一组用例的归属（迁移后的口径）───────────────────────────
///
/// 原先有两条用例钉的是**宿主内置 CodeArts 适配器**的会话式额度分类
/// （`adapter_for(ProviderKind::CodeArts).classify_conversation_error`）。
/// CodeArts 的实现已整体搬进提供商插件：宿主侧 `adapter_for(CodeArts)` 现在是
/// `missing_plugin` 的占位实现，它按设计**不认**任何厂商专属文案 —— 所以那两条
/// 用例在迁移后必然红，红的不是实现而是断言对象。
///
/// 现在钉的是**宿主侧契约**：插件会把 `{reset_at, status}` 原样交给
/// `mark_conversation_limited`，宿主必须一字不改落库。厂商侧的
/// 「认不认 insufficient quota」由插件的单测负责（`codearts/adapter.rs`）。
#[test]
fn quota_limited_with_a_reset_point_is_stored_verbatim() {
    let (_dir, service, id) = temp_service();
    // 插件侧算出的日池重置点：下一个北京零点（这里给一个显式的、非兜底的值）
    let now = logging::now_ms();
    let reset_at = now + 3 * 60 * 60 * 1000;
    let message = "上游报告 InferHub.4291.200：insufficient quota";
    let class = UpstreamErrorClass::QuotaLimited {
        reset_at: Some(reset_at),
        message: message.to_string(),
        upstream_code: Some(4291200),
        status: 403,
    };
    mark_conversation_limited(&service, &id, &single("glm-5.3-flash"), &class, message);
    let stored = rotate::account_limit_reset_at(&service, &id, "glm-5.3-flash");
    assert_eq!(
        stored, reset_at,
        "插件给的恢复时刻必须原样落库（宿主不重算、不夹逼）"
    );
}

#[test]
fn that_one_argument_is_the_divider_between_a_day_and_ten_minutes() {
    let (_dir, service, id) = temp_service();
    // 同一个账号库里放两条账号：一条按「透传恢复时刻」记账，一条按「写死
    // None」记账（同一个 rotate::mark_account_limited，只差那一个实参）。
    let pre_fix = service
        .store
        .add_account(
            &json!({"auth": {"accessToken": "at2"}, "account": {"uid": "quota-2"}}),
            None,
            None,
        )
        .expect("对照账号应当能建起来");
    let pre_fix_id = pre_fix["id"].as_str().expect("公开形态应带 id").to_string();

    let now = logging::now_ms();
    let reset_at = now + 3 * 60 * 60 * 1000;
    let message = "上游返回 403: insufficient quota";
    let class = UpstreamErrorClass::QuotaLimited {
        reset_at: Some(reset_at),
        message: message.to_string(),
        upstream_code: Some(4291200),
        status: 403,
    };
    mark_conversation_limited(&service, &id, &single("m-after"), &class, message);
    // 对照：另三个字段照旧，恢复时刻写成 None（= 没有时刻可用）
    rotate::mark_account_limited(&service, &pre_fix_id, "m-before", 403, Some(4291200), None, message);

    let after = rotate::account_limit_reset_at(&service, &id, "m-after");
    let before = rotate::account_limit_reset_at(&service, &pre_fix_id, "m-before");
    assert_eq!(after, reset_at, "透传时应落插件给的恢复时刻");
    let before_minutes = (before - now) / 60_000;
    assert!(
        before_minutes >= 9 && before_minutes <= 11,
        "没有恢复时刻时落的是存储层兜底冷却（10 分钟），实际 {before_minutes} 分钟"
    );
    // 分水岭本身：同一份分类结果，两种写法差出 2 小时以上 —— 白撞节拍就是从这里来的
    assert!(
        after - before > 2 * 60 * 60 * 1000,
        "透传与写死 None 的差距应当是「一整天 vs 10 分钟」量级，实际差 {} 分钟",
        (after - before) / 60_000
    );
}

const APIG_TOO_LARGE_BODY: &str = r#"{"error_msg":"Request entity too large","error_code":"APIG.0201","request_id":"apig-test"}"#;

fn fatal(status: u16) -> UpstreamErrorClass {
    UpstreamErrorClass::Fatal {
        status,
        message: format!("上游返回 {status}"),
        upstream_code: None,
    }
}

/// 413 说的是「这份字节太大」，重发一遍没有任何会变的量 ⇒ 不消耗原地重发预算。
/// 改造前它落到兜底那一档，三次 ×5 秒间隔 + 每次约 13 秒往返 = 客户端的 60 秒
/// 等待墙先到，面板只剩「408 客户端在响应完成前断开」，真因（413）埋在明细里。
#[test]
fn a_payload_size_rejection_gets_no_in_place_retry() {
    assert!(
        PAYLOAD_SIZE_REJECTION_STATUSES.contains(&413),
        "413 应当在「按体积拒收」名单里"
    );
    assert!(
        fallback_retry_advice(&fatal(413), 3, 413).is_none(),
        "预算还剩 3 次也不该给 413 提原地重发"
    );
}

/// 反对照：其它 4xx/未知失败照旧走兜底原地重发（这条改动只放开"体积拒收"那一格，
/// 没有把 400 这类"含义由上游决定"的码一并排除）。404 已于 issue #255 单独豁免
/// （路由 / 模型名类确定性失败，见 `DETERMINISTIC_NOT_FOUND_STATUSES`），不在此列。
#[test]
fn other_fatal_statuses_still_get_the_fallback_resend() {
    for status in [400u16, 409] {
        assert!(
            fallback_retry_advice(&fatal(status), 3, status).is_some(),
            "HTTP {status} 的语义由上游决定，兜底原地重发的既有行为不该变"
        );
    }
    assert!(
        !TRANSIENT_RETRY_STATUSES.contains(&413),
        "413 不该被当成瞬时抖动（否则瞬时那一档会把它重发回去）"
    );
}

/// 端到端：打到真实返回 413 的替身上身，**只发一次**（改造前是 1 + 3 次）。
#[tokio::test]
async fn a_real_413_response_is_sent_once_and_handed_back() {
    let (transport, hits, task) =
        mock_upstream(413, "application/json; charset=utf-8", APIG_TOO_LARGE_BODY).await;
    let mut budget = RetryBudget::new(3);
    let capture = crate::server::core::debug_traffic::TrafficCapture::begin("payload-too-large");
    // 适配器只提供「怎么判上游错误」这一半；413 的处置在**编排层**
    // （`transport::RetryBudget` + `fallback_retry_advice`），因此随便挑一个
    // 内置家即可。原先这里用 ZCode 的实例，它随实现搬到插件了 —— 换成本家
    // 走得通的 WorkBuddy，断言的仍是同一处语义。
    let result = send_with_retry(
        adapter_for(ProviderKind::WorkBuddy),
        &transport,
        &mut budget,
        Some(&capture),
        // 遥测是 `Arc`（编排层多处共享同一份），这里给它一个自己的实例
        &std::sync::Arc::new(RequestTelemetry::new()),
        false,
        // 图片响应类型与网络策略都不参与本用例（413 的处置在编排层）：
        // 给「非图片 + 无策略」的默认值
        None,
        None,
        None,
    )
    .await;
    task.abort();
    let failure = match result {
        Ok(_) => panic!("HTTP 413 不该被当成成功流"),
        Err(failure) => failure,
    };
    assert_eq!(
        1,
        hits.load(Ordering::SeqCst),
        "体积拒收的失败应当一次就交回，不该原地重发"
    );
    assert!(
        matches!(failure.class, UpstreamErrorClass::Fatal { status: 413, .. }),
        "状态码 413 要原样带回，不该被折成别的失败"
    );
}

#[test]
fn a_deterministic_404_skips_the_in_place_resend() {
    // issue #255 的形状：OfficeAce 对目录里有、套餐里没有的名字回
    // `404 {"code":null,"message":"Invalid model."}`，旧判据把它当普通 Fatal，
    // 原地重发 3 次 × 5 秒才换号——客户端白等 15 秒，换来的还是同一个 404。
    let not_found = UpstreamErrorClass::Fatal {
        status: 404,
        upstream_code: None,
        message: "上游返回 404: {\"code\":null,\"message\":\"Invalid model.\"}".to_string(),
    };
    assert!(
        fallback_retry_advice(&not_found, 3, 404).is_none(),
        "名字类确定性失败不该再原地重发"
    );
    // 对照：普通 400 仍走原地重发（400 的语义由上游定，重发是安全默认）
    let bad_request = UpstreamErrorClass::Fatal {
        status: 400,
        upstream_code: None,
        message: "上游返回 400: whatever".to_string(),
    };
    assert!(
        fallback_retry_advice(&bad_request, 3, 400).is_some(),
        "404 的豁免不许顺手把 400 也豁免了"
    );
}

// ── 出口记账：`send_or_cancel` 里那一行 note_egress_node ─────────────────────
//
// 这一条钉的是**接线**，不是判据。三档怎么分、名字怎么兜底由 `core::egress` 的
// 用例覆盖，落库形态由 `request_stats::record` 覆盖 —— 唯一没人管的是「真正发出
// 的那一刻，那一行调用还在不在」。少调一次不会报任何错，界面上的表现是一整列
// 「未记录」，只有真发一次请求才看得见。

/// 发一次（成败不论）之后，**这一轮**明细里记下的出口。
///
/// 用 413 收场是刻意的：它必然发出去、必然一次就交回（见上面那条用例），
/// 于是这个辅助函数不必为「没发出去所以没记」写分支 —— 记账发生在发送之前，
/// 与上游怎么回无关，正好把这一点也钉住。
async fn egress_after_one_send(
    proxy: Option<crate::server::core::proxies::ResolvedProxy>,
    prepared: Option<crate::server::core::proxy_rotate::PreparedRoute>,
    system_proxy_when_unset: bool,
) -> (Vec<crate::server::core::egress::EgressNode>, usize) {
    let (mut transport, hits, task) =
        mock_upstream(413, "application/json; charset=utf-8", APIG_TOO_LARGE_BODY).await;
    transport.proxy = proxy;
    transport.prepared_route = prepared;
    transport.system_proxy_when_unset = system_proxy_when_unset;
    let telemetry = Arc::new(RequestTelemetry::new());
    // 记账挂在「最后一条尝试」上（与 note_attempt_notice 同一契约），所以这里
    // 必须先起一轮 —— 生产里那一步由 provider_loop 的账号循环做
    telemetry.note_attempt_started("workbuddy", "wb-1");
    let mut budget = RetryBudget::new(3);
    let _ = send_with_retry(
        adapter_for(ProviderKind::WorkBuddy),
        &transport,
        &mut budget,
        None,
        &telemetry,
        false,
        None,
        None,
        None,
    )
    .await;
    task.abort();
    let details = telemetry.snapshot().attempts_detail;
    assert_eq!(1, details.len(), "一轮尝试应当只留一条明细");
    (details[0].egress_nodes.clone(), hits.load(Ordering::SeqCst))
}

/// 明确直连：既没有代理也没开系统代理，就要留下**一条** `direct` ——
/// 空表意味着「没记录」，与「确实直连」是两件事。
#[tokio::test]
async fn a_direct_send_records_an_explicit_direct_exit() {
    let (nodes, hits) = egress_after_one_send(None, None, false).await;
    assert_eq!(1, hits, "用例前提：这一发真的打到了替身");
    assert_eq!(1, nodes.len());
    assert_eq!(Some("direct"), nodes[0].kind.as_deref());
    assert!(nodes[0].host.is_empty() && nodes[0].id.is_empty(), "直连没有端点也没有池条目");
}

/// 轮询档：出口的**池条目 id** 要带上（名字会随订阅刷新变、端口会随监听器重建变，
/// 只有 id 能把日志里这一次和池里那一条对上），档位是 `proxy`。
///
/// `proxy` 与 `prepared_route` 都要给：生产里编排层照着准备结果把两者一起填上
/// （见 `provider_loop` 的 `TransportRequest` 构造）。出口快照认的是 **`plan.proxy`**
/// —— 那才是 `client_for_route_tls` 真正拿去建客户端的字段 —— 而 `prepared_route`
/// 只额外提供池条目 id。只给后者是个生产里不存在的状态，测不出真话。
#[tokio::test]
async fn a_rotated_send_records_the_pool_identity_it_actually_used() {
    let back = crate::server::core::proxies::ResolvedProxy {
        source: "custom".into(), protocol: "http".into(), host: "127.0.0.1".into(),
        // 指向一个没人监听的端口：出口在**发送之前**就已记账，这里刻意让请求
        // 失败，为的是证明「记的是打算走的出口」而不是「记的是成功的那些出口」
        port: Some(1), username: String::new(), password: String::new(), label: "香港一".into(),
    };
    let prepared = crate::server::core::proxy_rotate::PreparedRoute::for_test(back.clone(), "pool-node-7");
    let (nodes, _) = egress_after_one_send(Some(back), Some(prepared), false).await;
    assert_eq!(1, nodes.len());
    assert_eq!(("pool-node-7", "香港一"), (nodes[0].id.as_str(), nodes[0].name.as_str()));
    assert_eq!(Some("proxy"), nodes[0].kind.as_deref());
    assert_eq!(Some(1), nodes[0].port);
}

/// 账号没配代理但本家能力位要求跟随系统代理：那一档说得出「走系统代理」，
/// 端点则由操作系统决定 —— 如实标成 `system`，不能糊成直连。
#[tokio::test]
async fn a_system_proxy_send_is_not_reported_as_direct() {
    let (nodes, _) = egress_after_one_send(None, None, true).await;
    assert_eq!(1, nodes.len());
    assert_eq!(Some("system"), nodes[0].kind.as_deref());
    assert_ne!(Some("direct"), nodes[0].kind.as_deref());
}
