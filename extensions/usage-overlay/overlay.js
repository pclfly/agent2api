/**
 * 今日用量账单叠加（只读，零官方源码改动）。
 *
 * 读三个受保护接口，把“账号级账单读数”按 provider 汇总，并与官方
 * `/api/stats/summary` 的 Token 估算并列输出。绝不写入、绝不改动官方数据：
 * 输出里只有 provider 级数字与“被跳过”的原因计数，不含账号 id、名称或原始响应。
 *
 *   node overlay.js --url http://127.0.0.1:3065 [选项]
 *   --date YYYY-MM-DD      指定北京日期，默认今天（Asia/Shanghai）
 *   --auth-env NAME        仅从显式指定的环境变量取凭证；默认不带鉴权
 *   --auth-header NAME     authorization（默认 Bearer）、x-api-key 或 x-panel-token
 *   --timeout MS           单个 HTTP 请求总时限，含响应体（默认 10000）
 *   --max-age-ms N         账单读数新鲜度上限（默认 600000，即 10 分钟）
 *
 * 退出码：0 = 所有出现的读数都被计入；2 = 有读数被跳过（部分）；1 = 输入或接口错误。
 * 账单只收“当天 + 完整 + 新鲜”的读数；不满足就不覆盖，也不拿 0 顶替。
 */
'use strict';

const http = require('node:http');
const https = require('node:https');

const DAY = /^(\d{4})-(\d{2})-(\d{2})$/;
const BODY_LIMIT = 8 * 1024 * 1024;
const MAX_AGE_DEFAULT = 10 * 60_000;

const HELP = `今日用量账单叠加（只读，零官方源码改动）

  node overlay.js --url http://127.0.0.1:3065 [选项]

  --date YYYY-MM-DD      指定北京日期，默认今天（Asia/Shanghai）
  --auth-env NAME        仅从显式指定的环境变量取凭证；默认不带鉴权
  --auth-header NAME     authorization（默认 Bearer）、x-api-key 或 x-panel-token
  --timeout MS           单个 HTTP 请求总时限，含响应体（默认 10000）
  --max-age-ms N         账单读数新鲜度上限（默认 600000，即 10 分钟）

退出码：0 = 所有出现的读数都被计入；2 = 有读数被跳过（部分）；1 = 输入或接口错误。
账单只收“当天 + 完整 + 新鲜”的读数；不满足就不覆盖，也不拿 0 顶替。`;

class OverlayError extends Error {}

function fail(message) {
  throw new OverlayError(message);
}

function integerArg(raw, min, max, label) {
  if (!/^\d{1,10}$/.test(raw)) fail(`${label} 必须是整数`);
  const value = Number(raw);
  if (!Number.isSafeInteger(value) || value < min || value > max) fail(`${label} 超出范围`);
  return value;
}

function originOf(raw) {
  let url;
  try { url = new URL(raw); } catch { fail('--url 不是有效地址'); }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') fail('--url 只支持 http/https');
  if (url.username || url.password || url.search || url.hash) fail('--url 不能含凭证、查询串或锚点');
  if (url.pathname !== '/' && url.pathname !== '') fail('--url 只接受主机根路径');
  return { protocol: url.protocol, hostname: url.hostname, port: url.port || (url.protocol === 'https:' ? '443' : '80') };
}

function beijingToday(now = Date.now()) {
  const parts = new Intl.DateTimeFormat('en-CA', {
    timeZone: 'Asia/Shanghai', year: 'numeric', month: '2-digit', day: '2-digit',
  }).formatToParts(new Date(now));
  const pick = (type) => parts.find((part) => part.type === type)?.value;
  return `${pick('year')}-${pick('month')}-${pick('day')}`;
}

function validDay(day) {
  const match = DAY.exec(day);
  if (!match) return false;
  const [, y, m, d] = match.map(Number);
  const date = new Date(Date.UTC(y, m - 1, d));
  return date.getUTCFullYear() === y && date.getUTCMonth() === m - 1 && date.getUTCDate() === d;
}

function optionsFor(argv) {
  const o = { origin: null, date: null, authEnv: null, authHeader: 'authorization', timeout: 10_000, maxAge: MAX_AGE_DEFAULT };
  const seen = new Set();
  for (let i = 0; i < argv.length; i += 2) {
    const arg = argv[i];
    if (seen.has(arg)) fail('同一选项不能重复');
    seen.add(arg);
    const value = argv[i + 1];
    if (value == null || value.startsWith('--')) fail('未知选项或缺少参数；见 --help');
    switch (arg) {
      case '--url': o.origin = originOf(value); break;
      case '--date':
        if (!validDay(value)) fail('--date 需要 YYYY-MM-DD 的有效日期');
        o.date = value; break;
      case '--auth-env':
        if (!/^[A-Za-z_][A-Za-z0-9_]{0,63}$/.test(value)) fail('--auth-env 不是有效变量名');
        o.authEnv = value; break;
      case '--auth-header':
        o.authHeader = value.toLowerCase();
        if (!['authorization', 'x-api-key', 'x-panel-token'].includes(o.authHeader)) fail('不支持该鉴权头');
        break;
      case '--timeout': o.timeout = integerArg(value, 1, 120_000, '--timeout'); break;
      case '--max-age-ms': o.maxAge = integerArg(value, 1_000, 3_600_000, '--max-age-ms'); break;
      default: fail('未知选项；见 --help');
    }
  }
  if (!o.origin) fail('必须提供 --url');
  if (seen.has('--auth-header') && !o.authEnv) fail('--auth-header 只与 --auth-env 一起使用');
  if (!o.date) o.date = beijingToday();
  return o;
}

function reader(o, env) {
  const headers = { accept: 'application/json' };
  if (o.authEnv) {
    if (env.NODE_DEBUG || env.NODE_DEBUG_NATIVE) fail('请先关闭 Node 调试日志，再使用鉴权');
    const value = env[o.authEnv];
    if (typeof value !== 'string' || !value.length || value.length > 8192 || /[^\x21-\x7e]/.test(value)) {
      fail('鉴权环境变量未设置或不是有效的单行凭证');
    }
    headers[o.authHeader] = o.authHeader === 'authorization' ? `Bearer ${value}` : value;
  }
  const agent = new http.Agent({ keepAlive: false, proxyEnv: {} });
  const mod = o.origin.protocol === 'https:' ? https : http;

  function get(path) {
    return new Promise((resolve, reject) => {
      const req = mod.request({
        protocol: o.origin.protocol, hostname: o.origin.hostname, port: o.origin.port,
        agent, method: 'GET', path, headers,
      });
      const timer = setTimeout(() => req.destroy(new OverlayError('本机接口读取超时')), o.timeout);
      try {
        req.once('response', (response) => {
          const status = response.statusCode;
          if (status !== 200) {
            response.resume();
            reject(new OverlayError(status >= 300 && status < 400 ? '本机接口返回重定向，已拒绝跟随' : `本机接口返回 HTTP ${status}`));
            return;
          }
          if (String(response.headers['content-type'] || '').split(';')[0].trim().toLowerCase() !== 'application/json') {
            response.resume();
            reject(new OverlayError('本机接口未返回 application/json'));
            return;
          }
          if (Number(response.headers['content-length'] || 0) > BODY_LIMIT) {
            response.resume();
            reject(new OverlayError('响应超出大小上限'));
            return;
          }
          const chunks = [];
          let size = 0;
          response.on('data', (chunk) => {
            size += chunk.length;
            if (size > BODY_LIMIT) { req.destroy(new OverlayError('响应超出大小上限')); return; }
            chunks.push(chunk);
          });
          response.once('end', () => {
            let value;
            try { value = JSON.parse(Buffer.concat(chunks).toString('utf8')); } catch {
              reject(new OverlayError('本机接口返回的不是有效 JSON')); return;
            }
            resolve(value);
          });
          response.once('error', () => reject(new OverlayError('本机接口读取中断')));
        });
        req.once('error', (error) => {
          reject(error instanceof OverlayError ? error : new OverlayError('本机接口连接失败'));
        });
        req.end();
      } finally {
        const clear = () => clearTimeout(timer);
        req.once('close', clear);
      }
    });
  }
  return { get, close: () => agent.destroy() };
}

function machineInteger(value) {
  return Number.isSafeInteger(value) && value >= 0 ? value : null;
}

function text(value, max) {
  return typeof value === 'string' && value.length > 0 && value.length <= max ? value : null;
}

function summaryOf(value, day) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) fail('报表响应不是对象');
  if (value.startDate !== day || value.endDate !== day) fail('报表区间与指定日期不一致');
  if (!Array.isArray(value.providers)) fail('报表缺少 providers');
  const providers = new Map();
  for (const item of value.providers) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) fail('报表 providers 项无效');
    const id = text(item.provider, 128);
    if (!id || providers.has(id)) fail('报表 provider 字段无效或重复');
    const requests = machineInteger(item.requests);
    const tokens = machineInteger(item.tokens);
    const unpriced = machineInteger(item.unpricedRequests);
    const cost = item.costUsd == null ? 0 : item.costUsd;
    if (requests == null || tokens == null || unpriced == null || typeof cost !== 'number' || !Number.isFinite(cost) || cost < 0) {
      fail('报表 provider 计数无效');
    }
    providers.set(id, { requests, tokens, costUsd: cost, unpricedRequests: unpriced });
  }
  return providers;
}

function accountsOf(value) {
  const list = Array.isArray(value) ? value : value && typeof value === 'object' ? value.accounts : null;
  if (!Array.isArray(list)) fail('账号响应缺少 accounts');
  const accounts = new Map();
  for (const item of list) {
    if (!item || typeof item !== 'object') fail('账号项无效');
    const id = text(item.id, 512);
    const provider = text(item.provider, 128);
    if (!id || !provider) continue; // 游客/异常行不计，也不猜测归属
    if (accounts.has(id) && accounts.get(id) !== provider) fail('账号归属自相矛盾');
    accounts.set(id, provider);
  }
  return accounts;
}

function snapshotOf(value) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) fail('快照响应不是对象');
  if (!Array.isArray(value.results)) fail('快照响应缺少 results');
  return value.results;
}

const EMPTY_SKIPS = () => ({ stale: 0, incomplete: 0, wrongDay: 0, invalid: 0 });

function collect({ summary, accounts, results, day, now, maxAge }) {
  const rows = new Map();
  let unattributed = 0;
  const row = (provider) => {
    if (!rows.has(provider)) {
      rows.set(provider, {
        provider,
        reported: 0,
        spentToday: 0,
        requestStats: summary.get(provider) || null,
        skipped: EMPTY_SKIPS(),
      });
    }
    return rows.get(provider);
  };
  for (const provider of summary.keys()) row(provider);

  for (const result of results) {
    if (!result || typeof result !== 'object') fail('快照 results 项无效');
    const id = text(result.id, 512);
    if (!id) continue;
    const provider = accounts.get(id);
    if (!provider) {
      // 无法归属的读数不删除、不猜测：单独计数，整体标记为部分。
      unattributed += 1;
      continue;
    }
    const target = row(provider);
    const usage = result.usage;
    const reading = usage && typeof usage === 'object' ? usage : null;
    const spent = reading ? reading.spentToday : null;
    const lastSuccess = machineInteger(result.lastSuccessAt);
    if (!reading || reading.spentTodayComplete !== true) { target.skipped.incomplete += 1; continue; }
    if (reading.raw?.ledgerDay?.day !== day) { target.skipped.wrongDay += 1; continue; }
    if (typeof spent !== 'number' || !Number.isFinite(spent) || spent < 0) { target.skipped.invalid += 1; continue; }
    if (lastSuccess == null || lastSuccess > now + 60_000 || now - lastSuccess > maxAge) {
      target.skipped.stale += 1; continue;
    }
    target.reported += 1;
    target.spentToday += spent;
  }

  const providers = [];
  for (const entry of rows.values()) {
    const skipped = Object.values(entry.skipped).reduce((sum, n) => sum + n, 0);
    providers.push({
      provider: entry.provider,
      reported: entry.reported,
      spentToday: entry.reported ? Math.round(entry.spentToday * 1e6) / 1e6 : null,
      complete: entry.reported > 0 && skipped === 0,
      requestStats: entry.requestStats,
      skipped: entry.skipped,
    });
  }
  providers.sort((a, b) => String(a.provider).localeCompare(String(b.provider)));

  const reported = providers.reduce((sum, item) => sum + item.reported, 0);
  const skipped = providers.reduce((sum, item) => sum + Object.values(item.skipped).reduce((n, v) => n + v, 0), 0);
  return {
    date: day,
    source: 'bills',
    providers,
    totals: {
      reported,
      spentToday: reported ? Math.round(providers.reduce((sum, item) => sum + (item.spentToday || 0), 0) * 1e6) / 1e6 : null,
      unattributed,
      complete: reported > 0 && skipped === 0 && unattributed === 0,
    },
  };
}

async function run(o, env, now = Date.now()) {
  const source = reader(o, env);
  try {
    const q = `range=custom&startDate=${o.date}&endDate=${o.date}`;
    const [summaryRaw, accountsRaw, snapshotRaw] = await Promise.all([
      source.get(`/api/stats/summary?${q}`),
      source.get('/api/accounts'),
      source.get('/api/accounts/usage/snapshot'),
    ]);
    return collect({
      summary: summaryOf(summaryRaw, o.date),
      accounts: accountsOf(accountsRaw),
      results: snapshotOf(snapshotRaw),
      day: o.date, now, maxAge: o.maxAge,
    });
  } finally {
    source.close();
  }
}

async function main(argv) {
  if (!argv.length || (argv.length === 1 && ['--help', '-h'].includes(argv[0]))) {
    process.stdout.write(`${HELP}\n`);
    return 0;
  }
  const o = optionsFor(argv);
  const report = await run(o, process.env);
  process.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
  return report.totals.complete ? 0 : 2;
}

if (require.main === module) {
  main(process.argv.slice(2)).then((code) => { process.exitCode = code; }, (error) => {
    process.stderr.write(`错误：${error instanceof OverlayError ? error.message : '无法生成叠加报表'}\n`);
    process.exitCode = 1;
  });
}

module.exports = { OverlayError, optionsFor, originOf, beijingToday, validDay, summaryOf, accountsOf, snapshotOf, collect, run, HELP };