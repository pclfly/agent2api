// 路由 sidecar 的调度策略（纯函数，便于离线推演；不含网络与状态）。
//
// 三项 C 档语义在这里表达，宿主只做校验与绑定：
//   1. 优先级错开：按 (priority, accountRef) 排序求稳定 rank，再在**每个梯队内部**
//      按 rank 旋转起始位置；rank 来自稳定排序而非 id 哈希。
//   2. 主备去重：同一底层节点（group，缺省 host:port）只能占一个槽位。
//   3. 临时槽位：cold 节点受每账号 2 个、全局 16 个预算约束，空闲 15 分钟后
//      进入 dormant 并释放槽位，真实请求到达才唤醒。

export const TIERS = ['resident', 'manual', 'cold'];
export const MAX_PER_ACCOUNT = 2;
export const MAX_COLD_GLOBAL = 16;

export function identity(node) {
  const group = typeof node.group === 'string' ? node.group.trim() : '';
  if (group) return `group:${group}`;
  return `${node.protocol}://${node.host}:${node.port}`;
}

// 稳定 rank：优先级是主键，同优先级按 accountRef 字典序；只影响起点，不改集合。
export function accountRank(accounts, ref) {
  const list = [...accounts].sort((a, b) => (a.priority - b.priority) || a.ref.localeCompare(b.ref));
  const target = list.find((item) => item.ref === ref);
  if (!target) return 0;
  const peers = list.filter((item) => item.priority === target.priority);
  return Math.max(0, peers.findIndex((item) => item.ref === ref));
}

// 梯队内旋转：offset 只改变起点，不改变候选集合；每个梯队独立旋转，
// 避免所有账号仍然命中同一梯队的前两个节点。
export function orderNodes(nodes, rank = 0) {
  const tiers = new Map(TIERS.map((tier) => [tier, []]));
  for (const node of nodes) {
    const tier = tiers.has(node.tier) ? node.tier : 'manual';
    tiers.get(tier).push(node);
  }
  const ordered = [];
  for (const tier of TIERS) {
    const list = tiers.get(tier);
    if (!list.length) continue;
    const offset = ((rank % list.length) + list.length) % list.length;
    ordered.push(...list.slice(offset), ...list.slice(0, offset));
  }
  return ordered;
}

export function dedupe(nodes) {
  const seen = new Set();
  return nodes.filter((node) => {
    const key = identity(node);
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

// 预算检查：cold 节点按“已占用槽位 + 本账号已占”计；resident 不计临时预算。
export function overBudget(node, reservation, accountRef) {
  if (node.tier !== 'cold') return false;
  const accountCold = [...reservation.byAccount.get(accountRef) ?? []]
    .filter((id) => reservation.nodes.get(id)?.tier === 'cold').length;
  if (accountCold >= MAX_PER_ACCOUNT) return true;
  return reservation.cold >= MAX_COLD_GLOBAL;
}

// 主备挑选：优先沿用已有槽位（出口 pin），再按旋转后的顺序补足；
// 主备必须不同底层节点，且不能与本次请求已试节点重复。
export function pick(nodes, { rank = 0, tried = [], exclusions = [], sticky = [], blocked = () => false } = {}) {
  const triedSet = new Set([...tried, ...exclusions]);
  const usable = dedupe(nodes.filter((node) => !triedSet.has(node.id) && !blocked(node) && node.ready !== false));
  const ordered = orderNodes(usable, rank);
  const front = [];
  for (const id of sticky) {
    const node = ordered.find((item) => item.id === id);
    if (node && !front.some((item) => identity(item) === identity(node))) front.push(node);
  }
  for (const node of ordered) {
    if (front.some((item) => identity(item) === identity(node))) continue;
    front.push(node);
  }
  const main = front[0] ?? null;
  const backup = front.find((node) => main && identity(node) !== identity(main)) ?? null;
  return { main, backup, ordered: front };
}