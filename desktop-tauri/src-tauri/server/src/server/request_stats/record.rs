//! 请求统计的数据类型与 JSON 契约（唯一事实来源）。
//!
//! ── 字段名为什么逐个写 `#[serde(rename)]` ─────────────────────
//! 前端的统计报表与「模型请求日志」直接读这些键名，所以字段名**就是契约**。
//! 这里不用 `rename_all = "camelCase"` 而是逐字段显式写出：改动字段名时
//! diff 里必然出现 `rename` 那一行，不会因为「顺手调整 rename 策略」而
//! 静默改掉线上格式。
//!
//! ── `RequestEntry` 的序列化用途变了，但键名契约没变 ──────────
//! 改造前它整体序列化成 JSONL 的一行落盘；现在明细进 `requests` 表的**列**
//! （每字段一列，见 `db/schema.rs`），序列化只剩两个用途：
//!   - `report::entry_json` 把它转成 `/api/stats/requests` 的响应行
//!     （前端读的就是这套键名，所以 `rename` 一个都不能少）；
//!   - 迁移项解析**旧文件**（`parse_requests_jsonl`）反序列化回来。
//! 换句话说：它现在是「API 契约 + 旧格式解析器」，不再是落盘格式。
//!
//! ── 为什么读入侧全字段带 `default` ───────────────────────────
//! 两个地方要靠它容错，都还在生效：
//!   - **旧文件解析**（迁移项）：旧文件里的行可能跨好几个版本，
//!     缺少新字段的旧行必须还能读进来（缺的按 0 / 空算），否则升级一次
//!     就会把用户已有的曲线整段丢掉；
//!   - **聚合的三个 JSON 列**（`model_tokens` / `provider_stats` /
//!     `account_stats`）：整体读写，条目结构也可能随版本增加列，
//!     `default` 让「多一个键」不至于让整列解析失败。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::source::{ApiKeyAccum, ClientAccum, RequestSource, SOURCE_STATS_VERSION};

/// `request_raw` 的留存条数上限；正文完整保存，仅淘汰最旧的记录。
pub const MAX_RAW_ROWS: usize = 1000;

/// 查询分页的默认条数与上限。
/// 两个常量都被 `RequestStats::query_requests`（路由 `/api/stats/requests`）
/// 与 `api::stats_api` 的 `limit` 解析使用。
pub const DEFAULT_LIMIT: usize = 50;
pub const MAX_LIMIT: usize = 500;

/// 一条请求日志。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RequestEntry {
    /// 请求发起时刻（毫秒 Unix 时间戳）
    pub ts: i64,
    /// 本条请求的关联 id（调试模式的原始报文按它关联，见 `core::debug_traffic`）。
    ///
    /// 旧行没有这个键（本字段引入前落盘的），`default` 读成空串 ——
    /// 前端据此不显示「详情」入口。
    #[serde(default)]
    pub id: String,
    pub model: String,
    #[serde(rename = "accountId", default)]
    pub account_id: String,
    #[serde(rename = "accountName", default)]
    pub account_name: String,
    /// HTTP 状态码；还没发出请求就失败时用 0
    #[serde(default)]
    pub status: i64,
    #[serde(rename = "durationMs", default)]
    pub duration_ms: i64,
    /// 上游首帧到达相对请求开始的耗时（毫秒）。
    ///
    /// 与 OmniProxy 请求日志的 `ttfb_ms` 同义：把「等上游出首字」与「生成
    /// 完整段内容」两段耗时分开 —— 只有 durationMs 时，一个 30 秒的请求
    /// 看不出是上游慢还是内容长。
    ///
    /// ── 为什么是 `Option`（null）而不是 0 ─────────────────────────
    /// 「没测到」与「测到了 0ms」是两回事。None 只出现在「全程没有任何帧
    /// 到达」的请求上（转发前就失败）；中途断流的失败请求**照记** ——
    /// 它确实收到过首帧，首响与「这条是不是失败」无关（首响是计时，
    /// 不是消耗，与「失败清零 token」的口径不同）。
    /// 旧版本写出的行没有这个键，`default` 读成 None，前端显示「-」。
    #[serde(rename = "firstResponseMs", default)]
    pub first_response_ms: Option<i64>,
    /// 尝试次数（含首次），恒 ≥1
    #[serde(default = "one")]
    pub attempts: i64,
    /// 错误摘要，成功为 null
    #[serde(default)]
    pub error: Option<String>,
    #[serde(rename = "promptTokens", default)]
    pub prompt_tokens: i64,
    #[serde(rename = "completionTokens", default)]
    pub completion_tokens: i64,
    #[serde(rename = "totalTokens", default)]
    pub total_tokens: i64,
    #[serde(rename = "cacheReadTokens", default)]
    pub cache_read_tokens: i64,
    /// 上游按请求上报的**积分消耗**（例如 WorkBuddy 的 `usage.credit`）。
    ///
    /// 与 token 四列的差别：这是**计费读数**而不是整数计数，可以为小数
    /// （实测 WorkBuddy 在 0.03～0.31 之间），所以存储成可空的 REAL。
    /// `None` = 这一家没上报（旧行、不提供该读数的提供商，或失败的请求），
    /// 与「上报了 0」是两件事 —— 前端对前者显示「—」，对后者显示「0」。
    #[serde(rename = "credit", default)]
    pub credit: Option<f64>,
    /// 这条 `credit` 的**来源**：`"reported"` = 上游实报，`"estimate"` = 按
    /// Token 折算的预估值，空串 = 没有读数。
    ///
    /// ── 为什么必须与 credit 分开存 ──────────────────────────────
    /// 预估值不能与实报混为一谈：前者是「猜的」，后者是「上游扣的」。
    /// 报表与请求日志据此显示 `≈` 前缀与「包含预估」提示，用户一眼能分清
    /// 「这次真的花了 0.25」和「按倍率大致折算是 0.25」。合成一列会让整张
    /// 积分报表失去可信度（见 `core::upstream::credit_estimate` 的模块头）。
    #[serde(rename = "creditSource", default)]
    pub credit_source: String,
    /// 实际承载本次请求的 provider id（架构文档 §3.6）。
    ///
    /// ── 为什么是 `String` + 空串而不是 `Option<String>` ─────────
    /// 与 `accountId` / `accountName` 同一套「空串就是没有」的存储契约：
    /// 「旧版本写出的行没有这个键」「转发链一次都没发出去（选路前就失败）」
    /// 这两种情况在语义上都是「不知道是哪家承载的」，让它们收敛成同一个值，
    /// 下游（按 provider 聚合、API 透出、前端降级）就不必分三路判断。
    /// 空串在聚合层归入「未知」组，展示层显示「—」，**不给旧数据猜值**
    /// （旧数据全部来自单上游时代也不许补 workbuddy：那是猜，不是事实）。
    ///
    /// ── 为什么没有 `rename` 而只加 `default` ────────────────────
    /// 序列化出来的键名就是 `provider`，与字段名相同（本文件的 `rename` 都出现在
    /// 两者不一致的字段上）。`default` 保证缺键的旧行照常读入；空值**照给**
    /// （与 `accountId` / `accountName` 同一形态：键恒在、空串表示没有），
    /// 于是「有没有这个键」不再是前端要判的第三种情况。
    #[serde(default)]
    pub provider: String,
    /// **下游请求的**模型名（客户端请求体里的原值，映射 / 默认注入生效前；
    /// 空串 = 客户端没点名，或该行来自还没有此字段的旧版本）。
    ///
    /// 请求日志用它与 `upstreamModel` 分两行展示「⬆️ 转发的什么 / ⬇️ 请求的
    /// 什么」。**不要**把它与 `model` 混用：`model` 是请求侧的解析名（默认回落
    /// 已生效；映射不改写它 —— 映射语义重做后改写下沉到发送侧按家进行，见
    /// `pipeline::resolve_model` 的说明），客户端点名映射别名时它就是别名本身。
    #[serde(rename = "clientModel", default)]
    pub client_model: String,
    /// 实际发给上游的模型名（映射 + 备援按家改写后的最终值；空串 =
    /// 一次都没发出去就失败了，或该行来自还没有此字段的旧版本）。
    ///
    /// 与 `model` 的差别只在「改写发生过」时出现：下游请求 `gpt-4o` 映射到
    /// `deepseek-v4-pro`、或请求名经备援落到别家时，`model` 记请求侧解析名，
    /// 这里记上游真正收到、也真正认识的名字。
    ///
    /// **报表按模型聚合以本字段为统计键**（空串回落 `model`，见
    /// `fold_into_daily` 的 `model_stat_key`）：映射只是代名，实际请求的仍是
    /// 上游那一个模型，用量要记在真名名下 —— 否则同一个上游模型会在
    /// 「模型用量」里拆成「真名 + 各家别名」好几行。
    #[serde(rename = "upstreamModel", default)]
    pub upstream_model: String,
    /// **下游请求体里**客户端显式指定的思考等级（如 `max`；空串 = 没指定，
    /// 或该行来自还没有此列的旧版本）。识别键与归一规则见
    /// `core::model_rules::reasoning::read_client_level`。
    ///
    /// 请求日志的模型列用它给下游模型名带上 `(等级)` 后缀；与 `upstream_reasoning`
    /// 分开记，是因为「客户端要的档位」与「实际发给上游的档位」是两个读数
    /// （客户端没指定时映射绑定可以补一个；承载家也可能归并档位）。
    #[serde(rename = "clientReasoning", default)]
    pub client_reasoning: String,
    /// **实际随上游请求发出**的思考等级（空串 = 没有等级随行：客户端没指定且
    /// 映射没绑、「关闭思考」档、或一次都没发出去就失败了；或该行来自还没有
    /// 此列的旧版本）。客户端显式指定的等级字段原样随发送体上行（网关不删
    /// 客户端字段），对每一家都算「实际随请求发出的等级」。采集口径见
    /// `core::upstream::payload::send_body` —— 与 `upstream_model` 同点同时采集。
    #[serde(rename = "upstreamReasoning", default)]
    pub upstream_reasoning: String,
    /// **每一次上游尝试的明细**（`[{provider, status, error}]`，按发生顺序）。
    ///
    /// ── 与 `attempts` 的关系（这是本字段存在的全部理由）────────────
    /// `attempts` 只回答「试了几次」，`provider` 只回答「最后是谁扛的」——
    /// 中间那几轮换了谁、为什么换，在改造前**没有任何落点**，所以请求日志的
    /// 「重试」列只能显示一个没有信息量的「重试」标记。本字段就是那段历史。
    ///
    /// 条数上限：采集侧保证 `attempt_details.len() <= attempts`，而 `attempts`
    /// 的上界是 `MAX_ROUTE_ATTEMPTS + 1`（32+1）。采集侧另有
    /// `MAX_ATTEMPT_DETAILS`（24）的体积闸 —— 截断时明细会比 `attempts` 短，
    /// 前端据此显示「只保留前 N 条」（见 requests-panel）。
    ///
    /// ── 为什么存 JSON 文本列而不是拆表 ──────────────────────────
    /// 它是「一条明细的附属历史」，**整体读写**（写入时整份给、读取时整份取），
    /// 没有任何按单次尝试查询的需求。拆一张 `request_attempts` 表要引入
    /// 外键、级联删除与分页 join，而收益只是「能 SQL 查某一次尝试」——
    /// 那是排障场景，`sqlite3` 里对 JSON 列用 `json_each` 一样能查。
    /// 与 `request_daily` 的三个 `*Stats` JSON 列同一取舍（见 schema.rs）。
    ///
    /// ── 旧行怎么办 ──────────────────────────────────────────────
    /// `default` 读成空表：旧行没有这个键，空表是「不知道明细」，与「一次都没试」
    /// 不是一回事，但展示层对两者的处理相同（重试链为空时该列只在有敏感词命中
    /// 时才有内容）。与 `provider` 的空串同一约定：**不给旧数据猜值**。
    #[serde(rename = "attemptDetails", default)]
    pub attempt_details: Vec<AttemptDetail>,
    /// **选路决策快照**（`{strategy, sticky, stickyHit, picked, ordered[], blocked[]}`）。
    ///
    /// 「路由回放」的数据源：请求详情页按它画「当时为什么这么排」—— 与
    /// `attemptDetails` 互补，那边回答「试了谁、成没成」，这边回答「候选怎么
    /// 排、为什么是它先上」。采集点在选路层（`rotate::select_target_account`
    /// 产出、telemetry 槽位承载、记账点搬运），与敏感词同一「有采集才有值」。
    ///
    /// 旧行没有这个键，`default` 读成 Null；展示层对 Null 与缺失一视同仁
    /// （不渲染那一段）。存 JSON 与 attemptDetails 同一取舍（整体读写，不拆表）。
    #[serde(rename = "route", default)]
    pub route: Value,
    /// **本次请求命中的敏感词**（`[{word, count}]`，按次数降序；空表 = 没命中）。
    ///
    /// 结构与 `core::upstream::usage::SensitiveHit` **逐字段相同**（`word` /
    /// `count`）：那是它的产生处，这里只是落库的镜像。两处刻意不做类型别名、
    /// 各自独立定义 —— `request_stats` 是存储层，不该为了省一次转换就依赖
    /// `core::upstream` 的运行时类型（那样这个存储契约会被一个与存储无关的
    /// 模块绑住，将来转发层重构会牵动库格式）。
    ///
    /// 展示位置：请求日志「重试」列里的紫色标签（悬停看命中项），与 OmniProxy
    /// 的 `SensitiveMaskedTag` 同形。命中**不在**「日志」页展示 —— 逐条请求
    /// 有了这里的直接落点之后，日志页那层间接展示（曾靠模块自己打的应用日志）
    /// 整体移除。
    ///
    /// ── `word` 里装的是什么（随规则集更换而变）───────────────────
    /// 改造前是「命中的敏感词」（可维护词表里的词条）；现在是**命中的脱敏
    /// 规则标签**（如 `11128` / `cc_*=` / 模板句原文，见 `core::sanitize`）。
    /// 字段名与形状一字未改，前端的标签与悬停面板照常工作。
    ///
    /// 要排查「上游因为内容策略拒绝了这条请求」，看本字段 + 调试
    /// 模式的原始报文（请求日志的「详情」列）比看那行日志更完整。
    #[serde(rename = "sensitiveHits", default)]
    pub sensitive_hits: Vec<SensitiveHit>,
    /// **在途请求当前所处的转发阶段**（`connecting` / `waiting` / `streaming` /
    /// `retrying` / `queued`；空串 = 不在途 —— 终态行、旧行、转发前就失败的行）。
    ///
    /// 取值是 `core::upstream::usage::LogPhase::as_str()` 的字面量，与 OmniProxy
    /// 的 `LogPhase` 逐字相同；前端按它选文案（连接中 / 等待响应 / 响应中 /
    /// 重试中）与配色。
    ///
    /// ── 为什么与 status=0 同进同退 ──────────────────────────────
    /// 阶段只在转发期间存在：收尾（成功、失败、断连兜底、僵尸清扫）一律把它
    /// 清成空串。所以「有没有阶段」可以当「这一行还在跑」的第二个读数，但
    /// 判据仍是 `status` 那一列（前端 `isRunning`）—— 阶段是**读数**，不是判据：
    /// 库里万一出现「status=0 而阶段为空」的行（更早的版本写入），展示层回落成
    /// 通用的「进行中」，不会因此把它当成终态。
    ///
    /// ── 为什么在结构体末尾 ──────────────────────────────────────
    /// 与 `REQUEST_COLUMNS` / `decode_request` 的列序一致：这两个字段是 schema v6
    /// 加的列，只有排在最后才不牵动前面所有 `row.get(n)` 的序号（那条纪律见
    /// sql.rs 的列常量说明）。
    #[serde(default)]
    pub phase: String,
    /// **进入当前阶段**的时刻（毫秒时间戳，与 `ts` 同一口径；None = 不在途）。
    ///
    /// 本身不直接展示：`/api/stats/requests` 的响应里带的是**派生字段**
    /// `phaseElapsedMs`（现算「现在 - 这里」，见 `report::entry_json`，
    /// 与 `providerLabel` 同一手法）—— 让阶段计时与服务端时钟同源，
    /// 浏览器时钟偏了也不会算出离谱的读数。
    #[serde(rename = "phaseStartedAt", default)]
    pub phase_started_at: Option<i64>,
    /// **这条请求是不是模型测试发起的**（schema v7 加的列；旧行 `default` 读成
    /// false = 真实流量）。
    ///
    /// ── 为什么不是「猜出来」的 ─────────────────────────────────
    /// 测试请求与真实请求走的是同一条转发链路，明细里的一切读数（模型、账号、
    /// 状态码、用量）都真实且同形 —— 唯一的分野是「谁发起的」，而那只有入口
    /// （`api::model_test`）知道，所以它必须作为一列存下来。
    ///
    /// 用途只有两处，且方向相反：报表聚合**排除**它（人工反复发起的样本混进
    /// 趋势图会把真实流量读歪），请求日志**照常显示**并给它一枚「测试」标记
    /// （要能对照、要能翻查）。任何别的地方都不该读这一列 —— 尤其不要用它
    /// 来过滤转发或选路：它描述的是一次请求的来源，不是账号或模型的状态。
    ///
    /// 与 `phase` 同一位置纪律：新加的列排在结构体末尾，不牵动前面所有
    /// `row.get(n)` 的序号。
    #[serde(rename = "isTest", default)]
    pub is_test: bool,
    /// 请求发生时的统计分类与识别依据；旧行没有依据，不重新猜测来源。
    #[serde(flatten)]
    pub source: RequestSource,
}

/// 一个被命中的敏感词及其次数（存储契约）。
///
/// 与 `core::upstream::usage::SensitiveHit` 同形但各自独立定义，理由见
/// `RequestEntry::sensitive_hits`。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SensitiveHit {
    /// 命中的词
    #[serde(default)]
    pub word: String,
    /// 本次请求里命中的次数
    #[serde(default)]
    pub count: i64,
}

/// 单次上游尝试的明细（存储契约）。
///
/// 与 `core::upstream::usage::AttemptDetail` 同形但各自独立定义，理由同上。
/// `provider` 空串表示「这一轮没记下承载者」—— 采集侧保证它非空
/// （`note_attempt_started` 的入参就是 provider_id），所以空串只可能来自
/// 手工改过的库，展示层照常给占位文案。
///
/// ── `account` / `retries` / `notice` 是 schema v3 之前就有的吗 ──────
/// 不是：它们与 `account` 一起在「逐请求日志收敛」这次改造里加入，仍走
/// `attemptDetails` 那个 **JSON 文本列**，所以**不需要动数据库 schema**
/// （列本身早就存在，加的是 JSON 内部的键）。旧行的 JSON 里没有这三个键，
/// `default` 读成空串 / 空表 / None，展示层一视同仁地不渲染那几行。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AttemptDetail {
    /// 这一轮实际发送的 provider id
    #[serde(default)]
    pub provider: String,
    /// 这一轮承载的账号展示名（空串 = 该轮没有账号记录）
    #[serde(default)]
    pub account: String,
    #[serde(rename = "accountId", default)]
    pub account_id: String,
    #[serde(rename = "candidateId", default)]
    pub candidate_id: String,
    #[serde(rename = "memberId", default)]
    pub member_id: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub reasoning: String,
    #[serde(default)]
    pub reason: String,
    #[serde(rename = "stickyHit", default)]
    pub sticky_hit: bool,
    #[serde(rename = "startedAt", default)]
    pub started_at: Option<i64>,
    #[serde(rename = "responseAt", default)]
    pub response_at: Option<i64>,
    #[serde(rename = "finishedAt", default)]
    pub finished_at: Option<i64>,
    /// 这一轮的 HTTP 状态码（None = 未定论或传输层失败，见采集侧的说明）
    #[serde(default)]
    pub status: Option<i64>,
    /// 这一轮的失败摘要（成功时为 None）
    #[serde(default)]
    pub error: Option<String>,
    /// 这一轮**内部**的退避重试（空表 = 没重试过，见采集侧的说明）
    #[serde(default)]
    pub retries: Vec<RetryEvent>,
    /// 这一轮的提示（目前只有代理回退直连）
    #[serde(default)]
    pub notice: Option<String>,
    /// 这一轮实际发给上游的体字节数（None = 没发出去过）。采集侧的来由与
    /// 「只记体积不记内容」的口径见 `core::upstream::usage::AttemptDetail::body_bytes`。
    #[serde(rename = "bodyBytes", default)]
    pub body_bytes: Option<i64>,
    /// 这一轮**实际走出**的出口，按记录顺序（空表 = 没记录，**不是**直连）。
    ///
    /// 采集侧的口径见 `core::upstream::usage::AttemptDetail::egress_nodes`；这里
    /// 与那一份同形但各自独立定义（理由同 `AttemptDetail` 本身）。字段来源是
    /// `core::egress::EgressNode`，同样走 `attemptDetails` 那个 **JSON 文本列**
    /// —— 加的是 JSON 内部的键，**不需要动数据库 schema**，旧行读成空表。
    #[serde(rename = "egressNodes", default)]
    pub egress_nodes: Vec<crate::server::core::egress::EgressNode>,
    /// 出口记录被上限截断（保头）。旧行没有这个键，读成 false。
    #[serde(rename = "egressNodesTruncated", default, skip_serializing_if = "std::ops::Not::not")]
    pub egress_nodes_truncated: bool,
}

/// 一次尝试内部的退避重试（存储契约，与采集侧同形各自定义）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RetryEvent {
    /// 重试原因
    #[serde(default)]
    pub reason: String,
    /// 触发重试的 HTTP 状态码（None = 传输层失败）
    #[serde(default)]
    pub status: Option<i64>,
    /// 退避时长（毫秒）
    #[serde(rename = "delayMs", default)]
    pub delay_ms: u64,
}

/// `attempts` 的 serde 默认值（载入缺该字段的旧行时按 1 次算）
fn one() -> i64 {
    1
}

impl RequestEntry {
    /// 是否成功 —— 2xx **且**没有错误摘要。
    ///
    /// ── 为什么不能只看状态码 ───────────────────────────────────
    /// 流式请求的 HTTP 200 在「响应头已就绪」时就发出去了，之后上游断流、
    /// 上游错误帧、翻译失败都发生在响应体里（协议层把原因写进
    /// `RequestTelemetry::error`）。只按 2xx 判定会把这一类请求记成成功，
    /// 报表的成功率与按 provider 的成功数随之虚高 —— 这正是 CatPaw 有状态
    /// 流式分支暴露出来的问题。有错误摘要 = 这次请求没有完整成功。
    ///
    /// 非流式失败（4xx/5xx）状态码本身就不是 2xx，两条判定都命中，不冲突。
    /// 旧数据里没有 error 字段的行按 None 载入，2xx 仍算成功（口径不变）。
    pub(super) fn is_success(&self) -> bool {
        (200..300).contains(&self.status) && self.error.is_none()
    }

    /// 按**当前**口径归一后的副本：失败请求的 token 一律清零。
    ///
    /// ── 为什么需要它 ────────────────────────────────────────────
    /// 正常路径用不到 —— 明细进库前已经过 `NewRequestEntry::normalize`。
    /// 但**从旧文件导入的历史明细可能来自更早的版本**：1.x 的 `normalize` 只做
    /// 数值夹取，没有「失败清零」这一段，那时失败的请求也照记 token
    /// （旧文件里确有这类行：`status: 200` + 流未完整下发的摘要 + 六位数 token）。
    /// 回填聚合要拿这些旧行重算，必须先把它们过一遍今天的口径，
    /// 否则报表会把「失败也算用量」这个旧规则带进 token 曲线 ——
    /// 而当前契约是「失败的请求不产生用量」。
    ///
    /// 唯一调用点：`backfill::rebuild_legacy_days`（由**迁移项**在导入旧数据时
    /// 调用）。运行期不再有调用点 —— 库里的行都出自今天的 `normalize`。
    ///
    /// 幂等：已归一的条目再走一遍结果不变（失败的那几个字段恒为 0）。
    pub(super) fn normalized_for_aggregate(&self) -> Self {
        if self.is_success() {
            return self.clone();
        }
        let mut copy = self.clone();
        copy.prompt_tokens = 0;
        copy.completion_tokens = 0;
        copy.total_tokens = 0;
        copy.cache_read_tokens = 0;
        copy.credit = None;
        copy
    }
}

/// `record` 的入参。
///
/// 用结构体而非一长串参数：记账点在转发收尾处，字段会随切片增加
/// （错误分类、上游重试原因…），结构体加字段不破坏已有调用方。
/// `ts` 为 None 时取当前时间；数值字段都会夹到 ≥0，`attempts` 夹到 ≥1。
#[derive(Clone, Debug)]
pub struct NewRequestEntry {
    pub ts: Option<i64>,
    /// 本条请求的关联 id（调试模式原始报文的关联键；空串 = 不采）
    pub id: String,
    pub model: String,
    pub account_id: String,
    pub account_name: String,
    pub status: i64,
    pub duration_ms: i64,
    /// 上游首帧到达相对请求开始的耗时（采集点记绝对时刻，记账点做减法；
    /// `None` = 全程没有帧到达）。见 `RequestEntry::first_response_ms`。
    pub first_response_ms: Option<i64>,
    pub attempts: i64,
    pub error: Option<String>,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
    pub cache_read_tokens: i64,
    /// 上游按请求上报的积分消耗（可空：`None` = 没上报，不是 0；见
    /// `RequestEntry::credit`）
    pub credit: Option<f64>,
    /// `credit` 的来源（`"reported"` / `"estimate"` / 空串；见
    /// `RequestEntry::credit_source`）
    pub credit_source: String,
    /// 实际承载本次请求的 provider id（Agent2API 改造 W2b-T3 新增填入，
    /// W4 接上持久化：见 `normalize` 末尾的透传）。
    ///
    /// `None` = 一次都没发出去就失败了（请求体非法 / 模型不存在 / 无可用账号），
    /// 入库时归一成空串，聚合层归入「未知」组。
    pub provider: Option<String>,
    /// 下游请求的模型名（客户端原值；空串 = 未点名 / 未记录）
    pub client_model: String,
    /// 实际发给上游的模型名（空串 = 一次都没发出去 / 未记录）
    pub upstream_model: String,
    /// 下游请求显式指定的思考等级（空串 = 没指定；见 `RequestEntry::client_reasoning`）
    pub client_reasoning: String,
    /// 实际随上游请求发出的思考等级（空串 = 没有等级随行；见
    /// `RequestEntry::upstream_reasoning`）
    pub upstream_reasoning: String,
    /// 每一次上游尝试的明细（见 `RequestEntry::attempt_details`）。
    /// 空表 = 一次都没发出去（转发前就失败）或采集侧没记上。
    pub attempt_details: Vec<AttemptDetail>,
    /// 选路决策快照（见 `RequestEntry::route`）。Null = 没走到选路。
    pub route: Value,
    /// 本次请求命中的敏感词（见 `RequestEntry::sensitive_hits`）。空表 = 没命中。
    pub sensitive_hits: Vec<SensitiveHit>,
    /// 这条请求是不是模型测试发起的（见 `RequestEntry::is_test`；默认 false）。
    pub is_test: bool,
    /// 请求来源客户端（入口由 `User-Agent` 判别后带入，见 `RequestEntry::client`；
    /// 不采集的路径为空串）。模型测试没有下游 UA，保持空串 —— 「谁发起的」
    /// 那件事已经由 `is_test` 表达，这里不编一个 `test` 值出来。
    pub source: RequestSource,
}

impl NewRequestEntry {
    /// 用最少的必填项起头，其余字段直接改结构体字段补 ——
    /// 记账点早期可能只有模型/状态码，token 数要等上游响应解包后才有。
    pub fn new(model: impl Into<String>, status: i64) -> Self {
        Self {
            ts: None,
            model: model.into(),
            account_id: String::new(),
            account_name: String::new(),
            status,
            duration_ms: 0,
            first_response_ms: None,
            attempts: 1,
            error: None,
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cache_read_tokens: 0,
            credit: None,
            credit_source: String::new(),
            provider: None,
            client_model: String::new(),
            upstream_model: String::new(),
            client_reasoning: String::new(),
            upstream_reasoning: String::new(),
            id: String::new(),
            // 两条都是「有采集才有值」：转发前就失败的请求走 `record_early_failure`，
            // 那里构造的 telemetry 是空的，于是两个空表如实表达「没发生过尝试 /
            // 没命中过词」—— 而不是留一个需要读侧再判一次的 None
            attempt_details: Vec::new(),
            // 没走到选路时保持 Null（与旧行同一形态，展示层不渲染）
            route: Value::Null,
            sensitive_hits: Vec::new(),
            // 默认是真实流量；模型测试那一条由 `api::model_test` 显式改成 true
            // （`RecordContext::is_test` 一路带过来）
            is_test: false,
            // 客户端同样「有采集才有值」：入口取到 UA 才填（见 `RequestEntry::client`），
            // 拿不到 UA 的路径保持空串，前端显示占位符
            source: RequestSource::default(),
        }
    }

    /// 归一化成可入库的条目。
    ///
    /// 时间补全与数值夹取都集中在这里，于是 `record` 只处理「已合法」的数据。
    ///
    /// **失败请求的 token 一律清零**（契约要求）：上游返回错误时 usage 通常是
    /// 缺失的；万一某条错误响应带了半截 usage，清掉比记成「失败的请求也消耗了
    /// token」更符合报表语义 —— 那些 token 不会被计费，留在趋势图里会让
    /// 「失败暴增」看起来像「用量暴增」。
    pub(super) fn normalize(self) -> RequestEntry {
        let ts = self.ts.unwrap_or_else(super::clock::now_ms);
        // 「失败」= 非 2xx **或**带了错误摘要（与 `RequestEntry::is_success` 同一
        // 口径）：流式请求的 HTTP 200 在响应头阶段就发出去了，之后的上游断流/
        // 错误帧只能靠 `error` 表达。空串摘要按没有错误算（下面 filter 同口径）。
        let failed = !(200..300).contains(&self.status)
            || self.error.as_deref().is_some_and(|text| !text.is_empty());
        let token = |value: i64| if failed { 0 } else { value.max(0) };
        // 积分与 token 同一「失败清零」口径：失败的请求在日志里不展示用量
        // （`usageCell` 对失败行给「-」），留着半截积分读数会让这一列与
        // 「失败请求不记录用量」的既有说明自相矛盾。非有限值 / 负数只可能
        // 来自手改的库或上游溢出，按「没上报」处理而不是记成 0。
        let credit = if failed {
            None
        } else {
            self.credit.filter(|value| value.is_finite() && *value >= 0.0)
        };
        // provider 从入参透传到记账条目（W2b 留的丢弃点在此接上）。
        // `None`（转发链没走到选路就失败）与空串（上游返回了空 id）都归一成
        // **空串**：两者在报表语义上都是「未知承载者」，多一种表示只会让
        // 聚合与前端各写一遍「None 也算空」。trim 一下，避免旧文件或异常
        // 写入带进来的空白造出一个看不见的独立分组。
        let provider = self
            .provider
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
            .unwrap_or_default();
        RequestEntry {
            ts,
            // 关联 id 透传（trim 的理由同 provider）：空串 = 没生成 / 旧行
            id: self.id.trim().to_string(),
            model: self.model,
            account_id: self.account_id,
            account_name: self.account_name,
            status: self.status,
            duration_ms: self.duration_ms.max(0),
            // 首响透传：负值（时钟回拨造成的理论值）夹成 0 在记账点已做，
            // 这里只管「有没有」，None（没测到）原样保留
            first_response_ms: self.first_response_ms,
            attempts: self.attempts.max(1),
            error: self.error.filter(|text| !text.is_empty()),
            prompt_tokens: token(self.prompt_tokens),
            completion_tokens: token(self.completion_tokens),
            total_tokens: token(self.total_tokens),
            cache_read_tokens: token(self.cache_read_tokens),
            credit,
            // 来源标记同样跟「失败清零」走：credit 被清成 None 时来源必须一起清，
            // 否则会留下「有来源、没读数」的行，前端按来源显示 ≈ 却读不到数
            credit_source: if credit.is_none() {
                String::new()
            } else {
                self.credit_source.trim().to_string()
            },
            provider,
            // 双名透传（trim 的理由与 provider 相同：空白不该造出一个
            // 「看起来不同的名字」）；空串语义 = 没有点名 / 没有发出去
            client_model: self.client_model.trim().to_string(),
            upstream_model: self.upstream_model.trim().to_string(),
            // 两个等级列同一口径：trim 后透传，空串 = 没有等级
            client_reasoning: self.client_reasoning.trim().to_string(),
            upstream_reasoning: self.upstream_reasoning.trim().to_string(),
            // 决策快照透传（Null 或对象，原样入库 —— 形状由采集侧保证）
            route: self.route,
            // ── 两个明细字段的归一（本次改造）───────────────────────
            // 都做「清掉空项 + 夹到合理形状」，让读侧（SQL false 编码、前端渲染）
            // 拿到的永远是可直接消费的表：
            //   · provider 空串的明细项**保留**（它表达「这一轮没记下是谁」，
            //     与前缀字段 `provider` 的空串语义一致，读侧本来就要处理）；
            //   · error 空串收敛成 None（与 `error` 字段同一口径：空串不是错误）；
            //   · 敏感词的 count 夹到 ≥0（负数只可能来自手改的库，展示层不该
            //     为它写分支）；word 空的项**丢弃**（一个没有词的命中项没有
            //     任何信息量，留着只会渲染出一行「× 3」）。
            attempt_details: self
                .attempt_details
                .into_iter()
                .map(|item| AttemptDetail {
                    provider: item.provider.trim().to_string(),
                    // 账号名 trim 的理由与 provider 相同（空白不该造出一个
                    // 「看起来不同的名字」）；空串语义 = 该轮没有账号记录
                    account: item.account.trim().to_string(),
                    account_id: item.account_id.trim().to_string(),
                    candidate_id: item.candidate_id,
                    member_id: item.member_id,
                    model: item.model.trim().to_string(),
                    reasoning: item.reasoning.trim().to_string(),
                    reason: item.reason,
                    sticky_hit: item.sticky_hit,
                    started_at: item.started_at,
                    response_at: item.response_at,
                    finished_at: item.finished_at,
                    status: item.status,
                    error: item.error.filter(|text| !text.is_empty()),
                    // 重试链：reason 为空的项丢弃（同敏感词的 word 空项 ——
                    // 「重试了但不知道为什么」对读侧没有价值，只会多一行噪音），
                    // delay_ms 的负数（手改的库）夹成 0
                    retries: item
                        .retries
                        .into_iter()
                        .filter(|retry| !retry.reason.trim().is_empty())
                        .map(|retry| RetryEvent {
                            reason: retry.reason.trim().to_string(),
                            status: retry.status,
                            delay_ms: retry.delay_ms,
                        })
                        .collect(),
                    // notice 空串收敛成 None，理由同 error
                    notice: item.notice.filter(|text| !text.is_empty()),
                    // 体字节数原样透传（None = 这一轮没发出去；采集侧的理由见 usage 的字段说明）
                    body_bytes: item.body_bytes,
                    // 出口记录：清掉「没有信息量」的空项 + trim，截断位原样透传。
                    // 判据是**三个身份字段全空**才算空项 —— 静态档位（直连 / 系统
                    // 代理）本来就没有 host 与 id，只有 name 与 kind，按 host 判空
                    // 会把它们整批丢掉，而那正是「没记录」与「确实直连」的区别所在。
                    egress_nodes: item
                        .egress_nodes
                        .into_iter()
                        .filter(|node| !(node.name.trim().is_empty() && node.host.trim().is_empty() && node.kind.as_deref().unwrap_or("").is_empty()))
                        .map(|node| crate::server::core::egress::EgressNode {
                            id: node.id.trim().to_string(),
                            name: node.name.trim().to_string(),
                            host: node.host.trim().to_string(),
                            ..node
                        })
                        .collect(),
                    egress_nodes_truncated: item.egress_nodes_truncated,
                })
                .collect(),
            sensitive_hits: self
                .sensitive_hits
                .into_iter()
                .map(|hit| SensitiveHit {
                    word: hit.word.trim().to_string(),
                    count: hit.count.max(0),
                })
                .filter(|hit| !hit.word.is_empty())
                .collect(),
            // 终态行的两个阶段列恒为空：阶段是**在途**读数（合法值只有
            // `LogPhase` 的四个字面量），一条已经收尾的行没有「当前阶段」——
            // 写入侧不给值，读侧也就不必为「终态行带着阶段」写分支
            phase: String::new(),
            phase_started_at: None,
            // 来源标记原样透传（不做任何推导）：它是调用方（入口 handler）
            // 才知道的事实，存储层只负责把它带进库里
            is_test: self.is_test,
            // 分类在入口定稿，收尾时不因设置变动重新归类。
            source: self.source.normalized(),
        }
    }
}

/// 一条「进行中」行的**在途**字段（转发期间就已经确定、收尾前就该显示的那些）。
///
/// ── 为什么与 `NewRequestEntry` 分开 ──────────────────────────
/// 两者的写入时机与语义完全不同：
///   - `NewRequestEntry` 是**终态**：一次请求只写一次，补全所有列，失败清零
///     token 之类的口径都在 `normalize` 里；
///   - 这里是**在途快照**：一次请求会写若干次（每次状态真的变化时），只覆盖
///     转发期间就确定的那几列，且**绝不碰** status / error —— 那两列一旦有值，
///     前端就不再把这一行当成「进行中」（判据见 `ui/requests-panel.js` 的
///     `isRunning`），而转发中途的一次尝试失败只是换号前的插曲。
///
/// 字段全是转发链路上现成的读数（`core::upstream::usage` 的 telemetry 槽），
/// 采集侧一有值就回写：提供商与账号在选路那一刻、上游模型名在发送体定稿那一刻、
/// 尝试明细在每一轮尝试起头与定局时、首响在上游第一个字节到达时、脱敏命中在
/// 发送体处理时。
///
/// ── 覆盖式（最后一次为准）───────────────────────────────────
/// 与 telemetry 的 `note_attempt` 同一口径：429 换号之后真正承载请求的是最后
/// 那个账号，进行中行显示的也该是它，而不是第一次选中的那个。整份结构每次
/// **整体覆盖**写入这几列，不做增量（增量会让「换了谁」变成两次读数的拼合）。
///
/// ── 为什么没有 token 四件套 ─────────────────────────────────
/// 进行中行在前端**不显示用量**（`usageCell` 对进行中的行给空），而 usage 通常
/// 只在上游最后一个 chunk 才出现 —— 为一次看不见的更新多写一遍库没有意义，
/// 终态记账会把它们一次补齐。
#[derive(Clone, Debug)]
pub struct RunningProgress {
    /// 到此刻为止承载这一轮的 provider id（空串 = 还没走到选路）
    pub provider: String,
    /// 承载账号 id / 展示名（空串 = 走默认登录态，或还没选路）
    pub account_id: String,
    pub account_name: String,
    /// 实际发给上游的模型名（发送体定稿后才有值，空串 = 还没发出去）
    pub upstream_model: String,
    /// 实际随上游请求发出的思考等级（与 `upstream_model` 同点同时采集，
    /// 空串 = 还没有等级随行；口径见 `RequestEntry::upstream_reasoning`）
    pub upstream_reasoning: String,
    /// 到此刻为止**已经发出去**的账号数（口径同 `TelemetrySnapshot::attempts`，
    /// 恒 ≥1；前端「重试」列的标签与悬停面板的「共 N 次尝试」读它）
    pub attempts: i64,
    /// 首响：上游首帧到达相对请求开始的毫秒数（None = 首帧还没到）
    pub first_response_ms: Option<i64>,
    /// 当前阶段（`connecting` / `waiting` / `streaming` / `retrying` / `queued`，
    /// 见 `RequestEntry::phase`）—— 转发链路每换一个阶段回写一次。
    ///
    /// 为什么回收写**一定**带阶段：阶段是「现在在哪一步」的读数，它必须跟着
    /// 同一次状态变化一起落库；拆成两次写（先写阶段的几列、再写别的）会让读侧
    /// 有机会看到「上一轮的数据 + 这一轮的阶段」这种不存在的组合。
    pub phase: String,
    /// 进入当前阶段的时刻（毫秒时间戳）。除「连接中」之外，每次换阶段都有值；
    /// 「连接中」的起点是**请求开始时刻**，由在途回写用记账点的 `started_at`
    /// 兜底（见 `api::pipeline::live_row_sink`）。
    pub phase_started_at: Option<i64>,
    /// 到此刻为止的尝试明细（含**还没定局**的那一轮：`status` / `error` 都为空
    /// —— 前端据此把最后一条渲染成「进行中」，见 `ui/request-hover.js`）
    pub attempt_details: Vec<AttemptDetail>,
    pub route: Option<Value>,
    /// 本次请求命中的脱敏规则（空表 = 没命中）
    pub sensitive_hits: Vec<SensitiveHit>,
}

/// 按天聚合行（契约字段名与任务约定逐字一致）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DailyEntry {
    /// 本地时区自然日 `YYYY-MM-DD`
    pub date: String,
    #[serde(default)]
    pub requests: i64,
    #[serde(default)]
    pub successful: i64,
    #[serde(default)]
    pub tokens: i64,
    /// 命中缓存的输入 token 数
    #[serde(rename = "cacheHitTokens", default)]
    pub cache_hit_tokens: i64,
    /// 计入缓存口径的输入 token 数（命中率的分母）
    #[serde(rename = "cacheInputTokens", default)]
    pub cache_input_tokens: i64,
    /// 当天的按模型累计（**契约之外的补充字段**）。
    ///
    /// 为什么必须存在：`topModel` 要按区间跨天累计，而报表侧只从明细取近
    /// 7 天窗口（`SUMMARY_WINDOW_MS`），`"all"` / `"month"` 这类跨年区间
    /// 只能靠聚合行算模型占比；没有它，全年 tokens 冠军就只剩最近一周看得见。
    /// 前端只读自己认识的键，多一个 `modelTokens` 不影响既有契约。
    /// 单天无模型明细时整键省略（`skip_serializing_if`）——
    /// 这条在**旧文件解析**时仍生效（迁移读的就是旧格式），入库时那三个列由
    /// `sql::encode_accum` 统一写成 JSON 文本（空表则是 `[]`，
    /// 与 DDL 的默认值同形）。
    #[serde(rename = "modelTokens", default, skip_serializing_if = "Vec::is_empty")]
    pub model_tokens: Vec<ModelAccum>,
    /// 当天的按 provider 累计（**契约之外的补充字段**，W4 新增）。
    ///
    /// 为什么不复用 `modelTokens` 的容器：provider 维度要多两个列
    /// （成功数 / 失败数），塞进 `ModelAccum` 会让模型那侧多出两个永远没人读的
    /// 字段，也让「模型累计」这个概念的读者要自己分辨哪几个字段有意义。
    ///
    /// 与 `modelTokens` 同理，这份累计必须存在：`topModel` 之外的任何区间级
    /// 分组统计都要跨过报表读明细的窗口（`SUMMARY_WINDOW_MS`，`all` / `month`
    /// 可能跨年），只靠明细算会少掉一大段。
    /// 键名不沿用 `*Tokens` 是因为它承载的语义比 tokens 宽（请求数与成功数）。
    #[serde(rename = "providerStats", default, skip_serializing_if = "Vec::is_empty")]
    pub provider_stats: Vec<ProviderAccum>,
    /// 当天的按账号累计（**契约之外的补充字段**）。
    ///
    /// 与 `providerStats` 同一理由：区间级的账号用量排行要跨过报表读明细的
    /// 窗口，只有明细的话 `all` / `month` 会少掉一大段。
    #[serde(rename = "accountStats", default, skip_serializing_if = "Vec::is_empty")]
    pub account_stats: Vec<AccountAccum>,
    #[serde(rename = "clientStats", default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::server::request_stats) client_stats: Vec<ClientAccum>,
    #[serde(rename = "apiKeyStats", default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::server::request_stats) api_key_stats: Vec<ApiKeyAccum>,
    /// 来源维度回填版本，旧行默认 0；用于一次性修正历史回填口径。
    #[serde(rename = "sourceStatsVersion", default)]
    pub source_stats_version: i64,
}

impl DailyEntry {
    /// 空格子（新建某一天时用）
    pub(super) fn new(date: String) -> Self {
        Self {
            date,
            requests: 0,
            successful: 0,
            tokens: 0,
            cache_hit_tokens: 0,
            cache_input_tokens: 0,
            model_tokens: Vec::new(),
            provider_stats: Vec::new(),
            account_stats: Vec::new(),
            client_stats: Vec::new(),
            api_key_stats: Vec::new(),
            source_stats_version: SOURCE_STATS_VERSION,
        }
    }
}

/// 一组的**计费读数**：原生积分与美元成本**两个独立通道**。
///
/// ── 为什么必须分开而不是一个 `credit` ────────────────────────
/// 上游那个「消耗」槽里装的是两种东西：该家自己的积分（WorkBuddy 的
/// `usage.credit`、Loomy 的 `points_consumed`），以及**美元成本**
/// （Cline / OpenRouter 的 `usage.cost`，见
/// `core::upstream::usage::CreditUnit`）。一积分不等于一美元，把它们加进同一个
/// 合计得到的是一笔糊涂账 —— 用户同时有这两类账号时，排行卡那个数没有意义。
///
/// 两个通道各有自己的**覆盖率**（`*Requests`）：合计只覆盖了一部分请求时，
/// 界面要能说「12/40 条有读数」，否则部分覆盖会被当成全量结论。
///
/// ── 为什么用 `flatten` ──────────────────────────────────────
/// 三个维度（账号 / 提供商 / 模型）共用这一份字段，摊平之后日报 JSON 里的键
/// 与改造前**逐字相同**（`credit` / `creditRequests` / `creditEstimated`），
/// 新增的只有 `cost` / `costRequests` —— 旧日报行照常读成「这两个通道都没有
/// 读数」，不需要迁移。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CreditTotals {
    /// 原生积分合计。`None` = 一条读数都没有（旧数据、上游不报且不做估算的家）；
    /// `Some(0.0)` = 读了、合计确实是 0（限免档）。合成 0 会把「没采集」
    /// 显示成「免费」，所以两者必须区分。
    #[serde(default)]
    pub credit: Option<f64>,
    /// 参与积分合计的**请求条数**（覆盖率分子）。
    #[serde(rename = "creditRequests", default)]
    pub credit_requests: i64,
    /// 积分合计里是否混入了预估值（前端据此打 `≈`）。
    #[serde(rename = "creditEstimated", default)]
    pub credit_estimated: bool,
    /// **美元成本**合计（`credit_source = "cost"` 的那些请求）。
    /// 口径与 `credit` 相同：`None` ≠ `Some(0.0)`。
    #[serde(default)]
    pub cost: Option<f64>,
    /// 参与美元成本合计的请求条数。
    #[serde(rename = "costRequests", default)]
    pub cost_requests: i64,
}

impl CreditTotals {
    /// 是否两个通道都没有读数（读数侧据此决定显示「—」）。
    pub fn is_empty(&self) -> bool {
        self.credit.is_none() && self.cost.is_none()
    }

    /// 把一个读数并进它该去的那条通道。
    ///
    /// `None` 与 NaN / inf 一律按「这条没读数」处理：既不合计、也不动覆盖率
    /// （把「没上报」算成一条有读数会把覆盖率虚高，那是另一种假读数）。
    /// 估算标记只在原生通道上取「或」：预估本身只对原生计费的家生产
    /// （见 `core::upstream::credit_estimate`），美元通道不存在预估值。
    pub fn add(
        &mut self,
        credit: Option<f64>,
        measured: i64,
        estimated: bool,
        unit: crate::server::core::upstream::usage::CreditUnit,
    ) {
        let Some(credit) = credit.filter(|value| value.is_finite()) else {
            return;
        };
        match unit {
            crate::server::core::upstream::usage::CreditUnit::Cost => {
                self.cost = Some(self.cost.unwrap_or(0.0) + credit);
                self.cost_requests += measured.max(0);
            }
            crate::server::core::upstream::usage::CreditUnit::Native => {
                self.credit = Some(self.credit.unwrap_or(0.0) + credit);
                self.credit_requests += measured.max(0);
                self.credit_estimated |= estimated;
            }
        }
    }
}

/// 单个模型在某天的累计（聚合行的组成部分）
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelAccum {
    pub model: String,
    #[serde(default)]
    pub requests: i64,
    #[serde(default)]
    pub tokens: i64,
    /// 模型维度的计费读数。与账号 / 提供商同一份结构（两个通道 + 覆盖率）——
    /// 一个模型可能被路由到多家（其中一家按美元计费），所以这一维**天然可能
    /// 两个通道都有值**，这也是通道必须分开的直接原因。
    #[serde(flatten)]
    pub billing: CreditTotals,
}

/// 单个 provider 在某天的累计（聚合行的组成部分，W4 新增）。
///
/// 只存「成功数」而**不存失败数**：失败数 = `requests - successful`，
/// 存两份会出现「对手改过的库，两列对不上账」这种无法判定的状态，
/// 而报表要输出的 `failures` 由一次减法得出，没有信息损失。
///
/// `provider` 为空串表示当天有「未知承载者」的请求（旧版本写出的明细、
/// 或转发前就失败的请求）—— 与 `RequestEntry.provider` 同一口径。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProviderAccum {
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub requests: i64,
    #[serde(default)]
    pub successful: i64,
    #[serde(default)]
    pub tokens: i64,
    /// 这一组的计费读数（原生积分 + 美元成本，见 [`CreditTotals`]）。
    #[serde(flatten)]
    pub billing: CreditTotals,
}

/// 单个账号在某天的累计（聚合行的组成部分）。
///
/// 与 `ProviderAccum` 同形（requests / successful / tokens + 身份），
/// 因为两份累计回答的是同一个问题的两个视角：「谁承载的」与「哪个账号承载的」。
/// 失败数同样由减法得出，不另存一列（理由见 `ProviderAccum`）。
///
/// ── 为什么同时存 id 与 name ──────────────────────────────────
/// `accountId` 是身份、`accountName` 是**当时的展示名快照**：账号可以在账号页
/// 改名，名字变了不该把它拆成两行，所以身份只认 id（见 `push_account_accum`
/// 的匹配规则）；但名字也要一起留下 —— 账号被删除后（明细与聚合的寿命
/// 都长于账号记录）报表仍要显示一个可读的名字，而不是一串 id。
///
/// 两个字段都为空表示「不知道是谁承载的」：走默认登录态转发（未配置账号列表）
/// 或旧版本写出的行。与 provider 的空串同一口径，由展示层给占位文案。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccountAccum {
    #[serde(rename = "accountId", default)]
    pub account_id: String,
    #[serde(rename = "accountName", default)]
    pub account_name: String,
    /// 这一组的计费读数（原生积分 + 美元成本，见 [`CreditTotals`]）。
    ///
    /// 一个账号只会在**一家**名下计费，所以它的两个通道天然只有一条有值 ——
    /// 但结构上与另外两维共用同一份定义：三处一份实现，界面才能用同一个组件。
    #[serde(flatten)]
    pub billing: CreditTotals,
    #[serde(default)]
    pub requests: i64,
    #[serde(default)]
    pub successful: i64,
    #[serde(default)]
    pub tokens: i64,
}

/// 明细查询条件（「模型请求日志」页用）——
/// 路由 `/api/stats/requests` 的查询串解析结果（见 `api::stats_api`）
#[derive(Clone, Debug, Default)]
pub struct RequestQuery {
    pub offset: usize,
    /// 默认 `DEFAULT_LIMIT`，夹在 `[1, MAX_LIMIT]`
    pub limit: Option<usize>,
    /// 精确匹配模型名（`model` 列 = 解析后的名字，报表按它聚合的历史口径）；
    /// None 不过滤
    pub model: Option<String>,
    /// 精确匹配 provider id（`provider` 列）；None 不过滤。
    ///
    /// 空 id 的行（一次都没发出去就失败的请求）**筛不到** —— 那不是某一家的问题，
    /// 用 `status=error` 看它们更直接。界面的下拉也只列出现过的非空 id。
    pub provider: Option<String>,
    /// Some("") 精确匹配未记录客户端，None 不过滤。
    pub client: Option<String>,
    /// key:<id> / env / none / unknown，与报表的 filterValue 同口径。
    pub api_key: Option<String>,
    pub production_only: bool,
    pub completed_only: bool,
    /// `"ok"` = 2xx / `"error"` = 非 2xx / None 不过滤
    pub status: Option<String>,
    /// 起始毫秒时间戳（闭区间下界）
    pub start: Option<i64>,
    /// 结束毫秒时间戳（**开**区间上界）
    pub end: Option<i64>,
}

#[cfg(test)]
mod egress_nodes_storage {
    //! 出口记录这条观测的**存储侧契约**（采集侧见 `core::upstream::usage::egress_node_observation`）。

    use super::*;

    fn node(id: &str, port: Option<u16>) -> crate::server::core::egress::EgressNode {
        crate::server::core::egress::EgressNode {
            id: id.to_string(), name: id.to_string(), host: "127.0.0.1".into(),
            port, temporary: false, kind: Some("proxy".into()),
        }
    }

    fn attempt_with(nodes: Vec<crate::server::core::egress::EgressNode>, truncated: bool) -> AttemptDetail {
        AttemptDetail {
            provider: "p".into(), account: "a".into(), account_id: String::new(),
            candidate_id: String::new(), member_id: String::new(), model: String::new(),
            reasoning: String::new(), reason: String::new(), sticky_hit: false,
            started_at: None, response_at: None, finished_at: None, status: Some(200),
            error: None, retries: Vec::new(), notice: None, body_bytes: None,
            egress_nodes: nodes, egress_nodes_truncated: truncated,
        }
    }

    /// 顺序 / null 端口 / 截断位原样往返；未截断时不写那个键（省掉每行一个 false）。
    #[test]
    fn order_null_port_and_the_truncation_flag_survive_a_round_trip() {
        let entry = attempt_with(vec![node("a", Some(19101)), node("b", None), node("a", Some(19101))], true);
        let value = serde_json::to_value(&entry).unwrap();
        assert_eq!(
            vec!["a", "b", "a"],
            value["egressNodes"].as_array().unwrap().iter().map(|item| item["id"].as_str().unwrap()).collect::<Vec<_>>()
        );
        assert_eq!(serde_json::Value::Null, value["egressNodes"][1]["port"]);
        assert_eq!(true, value["egressNodesTruncated"]);
        let decoded: AttemptDetail = serde_json::from_value(value).unwrap();
        assert_eq!(entry.egress_nodes, decoded.egress_nodes, "摆动过 A → B → A 就该读出三段，合并会让「换过没有」失真");
        assert!(decoded.egress_nodes_truncated);
        let clean = serde_json::to_value(attempt_with(vec![node("a", Some(1))], false)).unwrap();
        assert!(clean.get("egressNodesTruncated").is_none());
    }

    /// 本字段引入前落盘的行读成空表、截断位 false —— 展示层据此说「未记录」，而不是「直连」。
    #[test]
    fn legacy_rows_mean_unrecorded_not_direct() {
        let legacy: RequestEntry = serde_json::from_value(serde_json::json!({
            "ts": 1, "model": "m", "attemptDetails": [{"provider": "p", "status": 200}],
        })).unwrap();
        assert!(legacy.attempt_details[0].egress_nodes.is_empty());
        assert!(!legacy.attempt_details[0].egress_nodes_truncated);
        let repacked = serde_json::to_value(&legacy).unwrap();
        assert_eq!(serde_json::json!([]), repacked["attemptDetails"][0]["egressNodes"]);
    }

    /// 归一：空项丢弃、静态档位（只有 name/kind）**必须留下**、身份字段 trim。
    ///
    /// 静态档位那一条是反空跑：按 host 判空实现的话，`direct` / `system` 会被整批
    /// 丢掉，于是「确实直连」变回「未记录」—— 而这两者的区别正是这个字段的全部意义。
    #[test]
    fn normalize_drops_noise_but_keeps_static_kinds() {
        let mut entry = NewRequestEntry::new("m", 200);
        let mut uninformative = node("", None);
        uninformative.name = "   ".into();
        uninformative.host = String::new();
        uninformative.kind = None;
        let direct = crate::server::core::egress::EgressNode {
            id: String::new(), name: "直连".into(), host: String::new(),
            port: None, temporary: false, kind: Some("direct".into()),
        };
        let mut padded = node("p1", Some(19101));
        padded.id = "  p1  ".into();
        padded.name = " 香港一 ".into();
        entry.attempt_details = vec![attempt_with(vec![uninformative, direct, padded], false)];
        let record = entry.normalize();
        let nodes = &record.attempt_details[0].egress_nodes;
        assert_eq!(2, nodes.len(), "无信息量的空项该丢，静态档位不该跟着一起丢");
        assert_eq!(Some("direct"), nodes[0].kind.as_deref());
        assert_eq!(("p1", "香港一"), (nodes[1].id.as_str(), nodes[1].name.as_str()));
        assert!(nodes[1].host.trim() == nodes[1].host, "trim 过就不该再有前后空白");
    }
}
