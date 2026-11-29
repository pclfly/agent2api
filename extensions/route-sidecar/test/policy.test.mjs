import assert from 'node:assert/strict';
import test from 'node:test';
import { accountRank, dedupe, identity, orderNodes, pick } from '../policy.mjs';

const node = (id, tier, extra = {}) => ({
  id, tier, protocol: 'http', host: '10.0.0.1', ready: true,
  port: 7000 + ([...id].reduce((sum, ch) => sum + ch.charCodeAt(0), 0) % 900),
  ...extra,
});

test('rank is stable: priority first, account ref breaks ties, never an id hash', () => {
  const accounts = [
    { ref: 'b', priority: 1 }, { ref: 'a', priority: 1 },
    { ref: 'z', priority: 0 }, { ref: 'c', priority: 2 },
  ];
  assert.equal(accountRank(accounts, 'z'), 0);
  assert.equal(accountRank(accounts, 'a'), 0);
  assert.equal(accountRank(accounts, 'b'), 1);
  assert.equal(accountRank(accounts, 'c'), 0);
  assert.equal(accountRank(accounts, 'unknown'), 0);
  // 输入顺序不影响 rank。
  assert.equal(accountRank([...accounts].reverse(), 'b'), 1);
});

test('rotation happens inside each tier and keeps the candidate set', () => {
  const nodes = [node('r1', 'resident'), node('r2', 'resident'), node('m1', 'manual'),
    node('m2', 'manual'), node('c1', 'cold')];
  const first = orderNodes(nodes, 0).map((item) => item.id);
  const second = orderNodes(nodes, 1).map((item) => item.id);
  assert.deepEqual(first, ['r1', 'r2', 'm1', 'm2', 'c1']);
  assert.deepEqual(second, ['r2', 'r1', 'm2', 'm1', 'c1']);
  assert.deepEqual([...first].sort(), [...second].sort());
  // 不改变梯队优先级：resident 永远在 manual 之前。
  assert.equal(second[0].startsWith('r'), true);
  assert.equal(orderNodes(nodes, 99).length, nodes.length);
});

test('dedupe collapses the same underlying node, by group or endpoint', () => {
  const nodes = [
    node('a', 'manual', { group: 'sub-1' }),
    node('b', 'manual', { group: 'sub-1', port: 7891 }),
    node('c', 'manual', { port: 7892 }),
    node('d', 'manual', { port: 7892, host: '10.0.0.1' }),
    node('e', 'manual', { port: 7893 }),
  ];
  assert.equal(identity(nodes[0]), 'group:sub-1');
  assert.deepEqual(dedupe(nodes).map((item) => item.id), ['a', 'c', 'e']);
});

test('main and backup never share the same underlying node', () => {
  const nodes = [
    node('a', 'manual', { group: 'same' }),
    node('b', 'manual', { group: 'same' }),
    node('c', 'manual', { port: 7999 }),
  ];
  const { main, backup } = pick(nodes, {});
  assert.equal(main.id, 'a');
  assert.equal(backup.id, 'c');
});

test('sticky nodes stay first and exclusions are skipped', () => {
  const nodes = [node('a', 'resident'), node('b', 'resident'), node('c', 'resident')];
  const { main, backup } = pick(nodes, { sticky: ['c'], exclusions: ['a'] });
  assert.equal(main.id, 'c');
  assert.equal(backup.id, 'b');
  assert.equal(pick(nodes, { exclusions: ['a', 'b', 'c'] }).main, null);
  assert.equal(pick(nodes, { blocked: (item) => item.id !== 'b' }).main.id, 'b');
});