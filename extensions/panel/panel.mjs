// 独立只读面板的取数与投影。零宿主改动：只调用受保护的 stats 接口。
// 安全边界：凭证只进 Authorization 头，不落 URL、不进日志、不进错误文本；
// 跨源重定向一律拒绝；输出只保留允许字段。

export const MAX_LIMIT = 200;
export const DEFAULT_LIMIT = 50;
const QUERY_KEYS = new Set(['from', 'to', 'provider', 'status', 'limit', 'offset', 'completedOnly', 'view']);
const ROW_FIELDS = ['rowId', 'id', 'ts', 'model', 'provider', 'status', 'durationMs',
  'firstResponseMs', 'promptTokens', 'completionTokens', 'totalTokens', 'credit',
  'creditSource', 'costUsd', 'isTest'];

const control = (text) => /[\u0000-\u001f\u007f]/.test(text);

export function buildQuery(input = {}) {
  const unknown = Object.keys(input).filter((key) => !QUERY_KEYS.has(key));
  if (unknown.length) throw new Error('未知查询参数');
  const params = new URLSearchParams();
  for (const key of ['from', 'to', 'offset']) {
    if (input[key] === undefined) continue;
    if (!Number.isInteger(input[key]) || input[key] < 0) throw new Error(`${key} 必须是非负整数`);
    params.set(key, String(input[key]));
  }
  if (input.limit !== undefined) {
    if (!Number.isInteger(input.limit) || input.limit < 1) throw new Error('limit 必须为正整数');
    params.set('limit', String(Math.min(input.limit, MAX_LIMIT)));
  }
  if (input.status !== undefined) {
    if (!Number.isInteger(input.status) || input.status < 100 || input.status > 599) {
      throw new Error('status 必须是三位状态码');
    }
    params.set('status', String(input.status));
  }
  if (input.provider !== undefined) {
    if (typeof input.provider !== 'string' || !input.provider || input.provider.length > 128
      || control(input.provider)) throw new Error('provider 不合法');
    params.set('provider', input.provider);
  }
  if (input.completedOnly !== undefined) {
    if (![0, 1, true, false].includes(input.completedOnly)) throw new Error('completedOnly 只能是 0/1');
    params.set('completedOnly', input.completedOnly ? '1' : '0');
  }
  if (input.view !== undefined) {
    if (input.view !== 'list') throw new Error('view 只支持 list');
    params.set('view', 'list');
  }
  return params.toString();
}

export function pageWindow(total, limit, offset) {
  if (!Number.isInteger(total) || total < 0) throw new Error('total 必须是非负整数');
  if (!Number.isInteger(limit) || limit < 1) throw new Error('limit 必须为正整数');
  if (!Number.isInteger(offset) || offset < 0) throw new Error('offset 必须是非负整数');
  const pages = Math.max(1, Math.ceil(total / limit));
  const page = Math.min(pages, Math.floor(offset / limit) + 1);
  return { page, pages, offset, limit, hasPrev: offset > 0, hasNext: offset + limit < total };
}

function scalar(value, max = 120) {
  if (value === null || value === undefined) return null;
  if (typeof value === 'number') return Number.isFinite(value) ? value : null;
  if (typeof value === 'boolean') return value;
  if (typeof value !== 'string') return null;
  const clean = [...value].filter((ch) => ch.codePointAt(0) >= 32 && ch.codePointAt(0) !== 127).join('');
  return clean.length > max ? clean.slice(0, max) : clean;
}

// 只保留允许字段；原响应里的 raw/detail/headers/错误正文一律丢弃。
export function projectRow(row) {
  if (!row || typeof row !== 'object') throw new Error('行不是对象');
  const out = {};
  for (const field of ROW_FIELDS) out[field] = scalar(row[field]);
  return out;
}

export function checkBase(baseUrl) {
  let url;
  try { url = new URL(baseUrl); } catch { throw new Error('地址不合法'); }
  if (url.username || url.password || url.search || url.hash) throw new Error('地址不得内嵌凭据、查询串或片段');
  const loopback = ['127.0.0.1', '::1', 'localhost'].includes(url.hostname);
  if (url.protocol !== 'https:' && !(url.protocol === 'http:' && loopback)) {
    throw new Error('只允许 https；本机回环可用 http');
  }
  return url;
}

export async function fetchPage({ baseUrl, token, query = '', fetchImpl = fetch } = {}) {
  const base = checkBase(baseUrl);
  if (typeof token !== 'string' || !token) throw new Error('缺少访问令牌');
  const target = `${base.origin}${base.pathname.replace(/\/$/, '')}/api/stats/requests${query ? `?${query}` : ''}`;
  const response = await fetchImpl(target, {
    method: 'GET',
    headers: { Authorization: `Bearer ${token}`, Accept: 'application/json' },
    redirect: 'follow',
  });
  if (!response.ok) throw new Error(`接口返回 HTTP ${response.status}`);
  let origin = base.origin;
  try { origin = new URL(response.url || target).origin; } catch { throw new Error('响应地址不可解析'); }
  if (origin !== base.origin) throw new Error('响应发生跨源跳转；已拒绝');
  let payload;
  try { payload = await response.json(); } catch { throw new Error('响应不是 JSON'); }
  if (!payload || payload.success !== true || !payload.data || !Array.isArray(payload.data.entries)) {
    throw new Error('响应不是 stats 成功信封');
  }
  const entries = payload.data.entries.map(projectRow);
  return {
    entries,
    total: Number.isInteger(payload.data.total) ? payload.data.total : null,
    matched: Number.isInteger(payload.data.matched) ? payload.data.matched : totalOf(entries),
  };
}

function totalOf(entries) {
  return entries.length;
}