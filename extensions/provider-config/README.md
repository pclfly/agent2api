# 官方 custom provider 预检

Python 3.9+，仅标准库。把 `core/custom_providers.rs::create` 的校验规则前置成离线
lint，回答“这家上游能不能直接作为官方自定义提供商接入”，避免为常见 provider
再写一份 Rust 适配器或 WASM 插件。

```powershell
'{"name":"合成上游","protocol":"chat_completions","baseUrl":"https://api.example.com/v1"}' |
  python -I -B check.py
python -I -B test_check.py
```

**规则与官方源码对齐**：`name` 去空白后 1–64 字符；`protocol` 接受
`chat_completions` / `responses` / `anthropic` / `bedrock` / `vertex`；`baseUrl` 必须是 http/https 且有主机、
末尾斜杠归一；`urlSuffix` 以 `?` 开头、无空白、≤128；`headers` ≤16 条、头名 ≤64
无空白冒号、值 ≤512；`anthropicToolType` 只接受 `custom`；`clientEmulation` 只接受
`opencode`；`balanceScheme` 取官方七个方案之一。

**拒绝的字段**：`apiKey` 属于账号而不是提供商；`models`/`mappings` 是建卡后的
登记项，不在这里预检。未知字段一律报错，防止把配置文件塞进建卡参数。

**协议选型**：后两种由宿主 converter 承接（`custom/protocol/{bedrock,vertex}_outbound.rs`，
官方只加协议枚举与模块路径），预检按同一份枚举放行；`bedrock_converse`、`vertex_gemini`
是动作名而不是协议，会被拒绝。

**脱敏**：`Authorization`、`x-api-key` 等头与疑似令牌的值在输出中替换为
`<redacted>`，只保留告警码；输出可以安全贴进工单。

退出码：0 可用；2 参数无效；3 官方能力不覆盖。
