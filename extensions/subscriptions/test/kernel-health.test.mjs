import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { Kernel } from '../kernel.mjs';

function writeSub(work, id, names) {
  const rawFile = join(work, `${id}.yaml`);
  const body = names.map((name) => `  - name: ${JSON.stringify(name)}\n    type: http\n    server: 127.0.0.1\n    port: 1`).join('\n');
  writeFileSync(rawFile, `proxies:\n${body}\n`);
  return rawFile;
}

function makeKernel(work, subscriptions, listeners) {
  const dir = join(work, 'kernel');
  mkdirSync(dir, { recursive: true });
  const stateFile = join(dir, 'state.json');
  writeFileSync(stateFile, JSON.stringify({ listeners }));
  const kernel = Object.create(Kernel.prototype);
  kernel.dir = dir;
  kernel.stateFile = stateFile;
  kernel.standins = {};
  kernel._stateLoaded = true;
  kernel.healthTests = new Map();
  kernel.healthFails = new Map();
  kernel.healthSuccesses = new Map();
  kernel.healthBusy = false;
  kernel.healthFailThreshold = 2;
  kernel.healthRecoverThreshold = 2;
  kernel.healthFreshMs = 10 * 60_000;
  kernel.healthProbe = 4;
  kernel.healthWorkers = 2;
  kernel.getSubscriptions = () => subscriptions;
  kernel.running = () => true;
  kernel.restarts = 0;
  kernel.restart = async () => { kernel.restarts += 1; };
  const statuses = new Map();
  kernel.calls = [];
  kernel.setStatus = (subId, name, ok, ms = 20) => {
    statuses.set(`${subId}::${name}`, ok ? { ok: true, ms } : { ok: false, ms: 0 });
  };
  kernel.testByName = async (subId, name) => {
    const key = `${subId}::${name}`;
    kernel.calls.push(key);
    const value = statuses.get(key);
    return value && value.ok ? { ok: true, ms: value.ms } : { ok: false, ms: 0, error: 'failed' };
  };
  return kernel;
}

test('failover switches to a healthy unlistened node, rotates when it fails, and moves back after recovery', async () => {
  const work = mkdtempSync(join(tmpdir(), 'agent2api-kernel-health-'));
  try {
    const subscriptions = [
      { id: 'sub-a', rawFile: writeSub(work, 'sub-a', ['A1', 'A2']) },
      { id: 'sub-b', rawFile: writeSub(work, 'sub-b', ['B1', 'B2']) },
    ];
    const listeners = [
      { subId: 'sub-a', name: 'A1', port: 19100, provider: 'p_sub-a' },
      { subId: 'sub-b', name: 'B1', port: 19101, provider: 'p_sub-b' },
    ];
    const kernel = makeKernel(work, subscriptions, listeners);
    kernel.setStatus('sub-a', 'A1', false);
    kernel.setStatus('sub-a', 'A2', true, 20);
    kernel.setStatus('sub-b', 'B1', true, 15);
    kernel.setStatus('sub-b', 'B2', true, 30);

    await kernel.healthRound();
    assert.deepEqual(kernel.standins, {}, 'one failure below threshold keeps the original node');
    assert.equal(kernel.restarts, 0);

    await kernel.healthRound();
    assert.deepEqual(kernel.standins, { 'sub-a::A1': { subId: 'sub-a', name: 'A2' } },
      'A1 fails twice and is replaced by the fastest healthy node that is not already listened');
    assert.equal(kernel.restarts, 1);

    kernel.setStatus('sub-a', 'A2', false);
    await kernel.healthRound();
    assert.deepEqual(kernel.standins, { 'sub-a::A1': { subId: 'sub-a', name: 'A2' } },
      'the failed standby is kept until it reaches the failure threshold');
    assert.equal(kernel.restarts, 1);

    await kernel.healthRound();
    assert.deepEqual(kernel.standins, { 'sub-a::A1': { subId: 'sub-b', name: 'B2' } },
      'a failed standby is replaced by the next healthy candidate, even from another subscription');
    assert.equal(kernel.restarts, 2);

    kernel.setStatus('sub-a', 'A1', true, 25);
    await kernel.healthRound();
    assert.deepEqual(kernel.standins, { 'sub-a::A1': { subId: 'sub-b', name: 'B2' } },
      'one successful probe is not enough to move back');
    assert.equal(kernel.restarts, 2);

    await kernel.healthRound();
    assert.deepEqual(kernel.standins, {}, 'the original node is restored after consecutive successes');
    assert.equal(kernel.restarts, 3);

    const state = JSON.parse(readFileSync(kernel.stateFile, 'utf8'));
    assert.deepEqual(state.listeners.map((item) => item.port), [19100, 19101],
      'listener ports stay fixed across failover and recovery');
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
});

test('healthRound keeps the original node when no backup candidate is available', async () => {
  const work = mkdtempSync(join(tmpdir(), 'agent2api-kernel-health-empty-'));
  try {
    const subscriptions = [{ id: 'sub-a', rawFile: writeSub(work, 'sub-a', ['A1']) }];
    const listeners = [{ subId: 'sub-a', name: 'A1', port: 19100, provider: 'p_sub-a' }];
    const kernel = makeKernel(work, subscriptions, listeners);
    kernel.setStatus('sub-a', 'A1', false);

    await kernel.healthRound();
    await kernel.healthRound();
    await kernel.healthRound();

    assert.deepEqual(kernel.standins, {});
    assert.equal(kernel.restarts, 0);
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
});

test('standin validation rejects listened, disabled, duplicate, or missing targets', () => {
  const work = mkdtempSync(join(tmpdir(), 'agent2api-kernel-health-validate-'));
  try {
    const subscriptions = [
      { id: 'sub-a', rawFile: writeSub(work, 'sub-a', ['A1', 'A2', 'A3']), disabled: ['A2'] },
      { id: 'sub-b', rawFile: writeSub(work, 'sub-b', ['B1', 'B2']) },
    ];
    const kernel = Object.create(Kernel.prototype);
    kernel.getSubscriptions = () => subscriptions;
    const listeners = [
      { subId: 'sub-a', name: 'A1', port: 19100 },
      { subId: 'sub-a', name: 'A3', port: 19103 },
      { subId: 'sub-b', name: 'B1', port: 19101 },
    ];
    const { byKey } = kernel._nodeCatalog();
    const catalog = new Set(byKey.keys());
    const sanitized = kernel._sanitizeStandins({
      'sub-a::A1': { subId: 'sub-b', name: 'B1' },
      'sub-a::A3': { subId: 'sub-b', name: 'B2' },
      'sub-b::B1': { subId: 'sub-b', name: 'B2' },
      'sub-a::missing': { subId: 'sub-a', name: 'A3' },
    }, listeners, catalog);
    assert.deepEqual(sanitized, { 'sub-a::A3': { subId: 'sub-b', name: 'B2' } });
    assert.deepEqual(kernel._sanitizeStandins({
      'sub-b::B1': { subId: 'sub-a', name: 'A2' },
    }, listeners, catalog), {}, 'disabled nodes cannot back a listener');

    const loaded = kernel._loadStandins({
      'sub-a::A1': { subId: 'sub-b', name: 'B2' },
      bad: { subId: 'sub-a' },
      '': { subId: 'sub-a', name: 'A3' },
    });
    assert.deepEqual(loaded, { 'sub-a::A1': { subId: 'sub-b', name: 'B2' } });
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
});
