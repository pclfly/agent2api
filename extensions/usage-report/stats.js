'use strict';

const { createHash } = require('node:crypto');
class ReportError extends Error {}
function fail(message) { throw new ReportError(message); }
const object = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
const nat = (v) => Number.isSafeInteger(v) && v >= 0;
const digest = (v) => createHash('sha256').update(v).digest('hex');

// Wire responses MUST be successful envelopes. Offline input may additionally be
// the already-unwrapped object returned by web_shim.httpCall.
function parsePage(input, wire) {
  if (!object(input) || Object.hasOwn(input, 'error')) fail('收到错误响应或无效页面');
  let page = input;
  if (wire || Object.hasOwn(input, 'success') || Object.hasOwn(input, 'data')) {
    if (input.success !== true || !object(input.data)) fail('管理接口未返回成功的数据封装');
    page = input.data;
  }
  if (Object.hasOwn(page, 'error') || Object.hasOwn(page, 'success') || !Array.isArray(page.entries) ||
      page.entries.length > 500 || ![page.total, page.matched, page.running].every(nat) ||
      page.running > page.matched || page.matched > page.total || page.entries.length > page.matched) {
    fail('列表或分页计数不符合 requests 接口契约');
  }
  return page;
}

function optionalText(value, max) {
  if (value == null) return '';
  if (typeof value !== 'string' || value.length > max) fail('明细字段类型或长度无效');
  return value;
}
function reading(value, integer = false) {
  if (value == null) return null;
  if (typeof value !== 'number' || !Number.isFinite(value) || value < 0 || (integer && !nat(value))) {
    fail('读数必须是非负 JSON 数字');
  }
  return value;
}
function project(v) {
  if (!object(v) || !nat(v.ts) || !nat(v.status) ||
      (v.rowId != null && (!nat(v.rowId) || v.rowId === 0)) ||
      (v.error != null && typeof v.error !== 'string') || (v.isTest != null && typeof v.isTest !== 'boolean') ||
      (v.costPriced != null && typeof v.costPriced !== 'boolean') ||
      (v.costPriced === false && v.costUsd != null)) fail('明细不符合 requests 接口契约');
  return {
    rowId: v.rowId ?? null,
    id: optionalText(v.id, 2048).trim(),
    ts: v.ts,
    status: v.status,
    provider: optionalText(v.provider, 256).trim(),
    hasError: v.error != null,
    isTest: v.isTest,
    credit: reading(v.credit),
    source: optionalText(v.creditSource, 256),
    pricedUsd: reading(v.costUsd),
    tokens: reading(v.totalTokens, true),
  };
}

// Only facts used by this report enter the head probe. Do not retain the original
// row or hash unrelated volatile fields such as phaseElapsedMs or providerLabel.
function headSignature(page) {
  return digest(JSON.stringify([page.total, page.matched, page.running,
    page.entries.length ? project(page.entries[0]) : null]));
}

// Kinds of credit are selected ONLY from the explicit per-request source. Official's
// model-pricing costUsd is parallel to, not a fallback for, an upstream cost reading.
const CATEGORIES = ['upstreamUsd', 'nativeCredit', 'estimatedNativeCredit', 'unknownCredit', 'pricedUsd', 'totalTokens'];
class Meter {
  constructor(maySum) { this.maySum = maySum; this.rows = 0; this.zeroRows = 0; this.units = 0n; this.scale = 0; }
  add(value) {
    this.rows++;
    if (value === 0) { this.zeroRows++; return; }
    if (!this.maySum) return;
    // Add exact base-ten renderings; do not round every row to cents.
    const [mantissa, exponent = '0'] = String(value).toLowerCase().split('e');
    const [whole, fraction = ''] = mantissa.split('.');
    const scale = fraction.length - Number(exponent);
    if (scale > this.scale) { this.units *= 10n ** BigInt(scale - this.scale); this.scale = scale; }
    this.units += BigInt(whole + fraction) * 10n ** BigInt(this.scale - scale);
  }
  result() {
    if (!this.maySum || this.rows === 0) return { rows: this.rows, zeroRows: this.zeroRows, sum: null };
    const digits = String(this.units).padStart(this.scale + 1, '0');
    const fraction = this.scale ? digits.slice(-this.scale).replace(/0+$/, '') : '';
    return { rows: this.rows, zeroRows: this.zeroRows,
      sum: (this.scale ? digits.slice(0, -this.scale) : digits) + (fraction ? `.${fraction}` : '') };
  }
}
class Group {
  constructor(providerKnown) {
    this.completed = 0; this.success = 0; this.failure = 0;
    this.missingCredit = 0; this.missingPricedUsd = 0;
    this.meters = Object.fromEntries(CATEGORIES.map((k) => [k, new Meter(
      k === 'upstreamUsd' || k === 'pricedUsd' || k === 'totalTokens' ||
      (providerKnown && (k === 'nativeCredit' || k === 'estimatedNativeCredit'))
    )]));
  }
  add(row) {
    this.completed++;
    if (row.status >= 200 && row.status < 300 && !row.hasError) this.success++; else this.failure++;
    if (row.credit == null) this.missingCredit++;
    else {
      const k = row.source === 'cost' ? 'upstreamUsd' : row.source === 'reported' ? 'nativeCredit'
        : row.source === 'estimate' ? 'estimatedNativeCredit' : 'unknownCredit';
      this.meters[k].add(row.credit);
    }
    if (row.pricedUsd == null) this.missingPricedUsd++; else this.meters.pricedUsd.add(row.pricedUsd);
    if (row.tokens != null) this.meters.totalTokens.add(row.tokens);
  }
  result() {
    return { completed: this.completed, success: this.success, failure: this.failure, missingCreditRows: this.missingCredit,
      missingPricedUsdRows: this.missingPricedUsd,
      ...Object.fromEntries(CATEGORIES.map((k) => [k, this.meters[k].result()])) };
  }
}

// Only public provider slugs may be printed verbatim. User-defined identifiers get
// distinct aliases within each report, even when they contain a name or an address.
const PUBLIC = new Set(`workbuddy workbuddy-intl raccoon catpaw autoclaw autoclaw-intl qoder qoder-intl
  codearts cline-free cline-pass accio accio-cn zcode zcode-intl trae loomy kuku monkeycode monkeycode-intl
  commandcode antigravity officeace orcaterm chatglm modelscope modelscope-intl atomcode lobsterai openrouter
  claude-subscription chatgpt-subscription codex-subscription`.split(/\s+/));

class Scan {
  constructor(o) {
    this.o = o; this.first = null; this.pages = 0; this.rawRows = 0;
    this.strongIds = new Set(); this.weakPairs = new Set(); this.strongPairs = new Set();
    this.previous = null; this.reasons = new Set(); this.drift = false;
    this.counts = { uniqueRows: 0, duplicatesOrCollisions: 0, withoutIdentity: 0, outsideWindow: 0,
      excludedProvider: 0, excludedTests: 0, unknownTestFlag: 0, excludedRunning: 0 };
    this.rawRunning = 0; this.weakRows = 0; this.aliases = 0;
    this.overall = new Group(false); this.groups = new Map();
  }
  mark(code, drift = true) { this.reasons.add(code); if (drift) this.drift = true; }
  atLimit() {
    // Conservative on an exact boundary: a bounded export is not advertised as complete.
    if (this.rawRows >= this.o.maxRows) this.mark('row_limit', false);
    if (this.pages >= this.o.maxPages) this.mark('page_limit', false);
    return this.reasons.has('row_limit') || this.reasons.has('page_limit');
  }
  page(page, wire) {
    this.pages++;
    const { total, matched, running } = page;
    if (!this.first) this.first = { total, matched, running };
    else if (this.first.total !== total || this.first.matched !== matched || this.first.running !== running) this.mark('counts_changed');
    if (wire && running !== 0) this.mark('completed_filter_ignored');
    for (const item of page.entries) {
      if (this.rawRows >= this.o.maxRows) break;
      this.row(project(item), wire);
    }
  }
  row(r, wire) {
    this.rawRows++;
    if (r.status === 0) this.rawRunning++;
    const prev = this.previous;
    if (prev && (r.ts > prev.ts || (r.ts === prev.ts && r.rowId !== null && prev.rowId !== null && r.rowId > prev.rowId))) this.mark('order_changed');
    this.previous = { ts: r.ts, rowId: r.rowId };

    // Distinct rowIds remain distinct even if correlation id and timestamp coincide.
    // A mixed/legacy collision has no reliable discriminator. Count the first and flag it.
    const pair = r.id ? digest(JSON.stringify([r.id, r.ts])) : null;
    if (r.rowId === null && pair === null) {
      // No safe discriminator: leave it out of the totals and expose the omitted count.
      this.counts.withoutIdentity++; this.mark('no_identity', false); return;
    }
    const duplicate = r.rowId !== null ? (this.strongIds.has(r.rowId) || (pair && this.weakPairs.has(pair)))
      : (this.weakPairs.has(pair) || this.strongPairs.has(pair));
    if (r.rowId !== null) { this.strongIds.add(r.rowId); if (pair) this.strongPairs.add(pair); }
    else { this.weakPairs.add(pair); this.weakRows++; }
    if (duplicate) { this.counts.duplicatesOrCollisions++; this.mark('duplicate_or_ambiguous_id'); return; }
    this.counts.uniqueRows++;
    if (r.ts < this.o.start || r.ts >= this.o.end) {
      this.counts.outsideWindow++; if (wire) this.mark('time_filter_ignored'); return;
    }
    if (this.o.providers.size && !this.o.providers.has(r.provider)) {
      this.counts.excludedProvider++; if (wire && this.o.providers.size === 1) this.mark('provider_filter_ignored'); return;
    }
    if (this.o.productionOnly) {
      if (r.isTest == null) { this.counts.unknownTestFlag++; this.mark('no_test_flag', false); return; }
      if (r.isTest) { this.counts.excludedTests++; if (wire) this.mark('test_filter_ignored'); return; }
    }
    if (r.status === 0) { this.counts.excludedRunning++; if (wire) this.mark('completed_filter_ignored'); return; }
    if (!this.groups.has(r.provider)) {
      if (this.groups.size >= 512) fail('provider 分组过多；请缩小窗口或指定 provider');
      const label = !r.provider ? null : PUBLIC.has(r.provider) ? r.provider : `custom#${++this.aliases}`;
      this.groups.set(r.provider, { label, group: new Group(Boolean(r.provider)) });
    }
    this.overall.add(r);
    this.groups.get(r.provider).group.add(r);
  }
  finish() {
    if (!this.first) fail('没有成功页面');
    if (this.counts.uniqueRows !== this.first.matched) this.mark('matched_not_covered', false);
    if (this.rawRows === this.first.matched && this.rawRunning !== this.first.running) this.mark('running_count_mismatch');
    const providers = Array.from(this.groups.values(), ({ label, group }) => ({ provider: label, ...group.result() }));
    providers.sort((a, b) => String(a.provider ?? '').localeCompare(String(b.provider ?? ''), 'en'));
    return { window: { startInclusiveMs: this.o.start, endExclusiveMs: this.o.end },
      scope: { completedOnly: true, productionOnly: this.o.productionOnly, providerFilterCount: this.o.providers.size },
      total: this.overall.result(), providers,
      completeness: { complete: !this.reasons.size, reasons: [...this.reasons], drift: this.drift,
        pages: this.pages, scanned: this.rawRows, headVerified: this.headVerified ?? null,
        firstPageCounts: this.first, weakIdentityRows: this.weakRows, ...this.counts } };
  }
}
module.exports = { ReportError, fail, parsePage, headSignature, Scan };
