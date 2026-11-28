// 稳定 ID 仍用于存量账号；Rust 执行体恢复前不开放添加和调用。
// Kiro 已由「提供商增强」插件实现（2026-11），与后端
// `core/providers/availability.rs` 的 SUSPENDED_IDS 同步移出。
export const SUSPENDED_PROVIDER_IDS: ReadonlySet<string> = new Set([
  'cursor',
  'devin',
  'factory',
  'zed',
  'grok',
  'minimax-code',
  'minimax-code-global',
  // 千问办公国际版：登录链路被上游挡住（只认它自己的回调地址），
  // 添加不了账号，先从可见列表摘掉；国内版 (`qwenwork`) 不受影响。
  'qwenwork-intl',
  'qwenwork-enterprise',
  'kimi-work',
  'opendesign',
  'nous-portal',
  'claude-subscription',
  'codex-subscription',
  'chatgpt-subscription',
  'copilot-subscription',
  'gemini-subscription',
])

export function isSuspendedProvider(id: string): boolean {
  return SUSPENDED_PROVIDER_IDS.has(id)
}

// 曾用 `HIDDEN_ADD_ACCOUNT_PROVIDER_IDS` 把 LobsterAI 的新增入口单独摘掉
// （理由是封号严重）。那不是「没有执行体」，不该与 `SUSPENDED_PROVIDER_IDS`
// 混为一谈：执行体一直在（「提供商增强」插件实现），只是入口被藏了起来，
// 于是用户既看不到这家、也无从判断是自己没装插件还是被有意隐藏。
// 现在统一由插件里的提供商启停（`plugins.json` 的 `providers.lobsterai`）
// 表达「这家现在开不开」，本文件不再维护第二份隐藏名单。
export function isAddAccountProviderHidden(id: string): boolean {
  return isSuspendedProvider(id)
}
