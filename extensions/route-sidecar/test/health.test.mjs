import assert from 'node:assert/strict';
import net from 'node:net';
import test from 'node:test';
import { HealthMonitor, probeTcp } from '../health.mjs';

async function listen() {
  const server = net.createServer((socket) => socket.end());
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  return { server, port: server.address().port };
}

test('probe distinguishes an open port from a closed one', async () => {
  const { server, port } = await listen();
  assert.equal(await probeTcp('127.0.0.1', port), true);
  await new Promise((resolve) => server.close(resolve));
  assert.equal(await probeTcp('127.0.0.1', port, 300), false);
});

test('consecutive failures mark a node unready and cooldown pauses probing', async () => {
  const { server, port } = await listen();
  const node = { id: 'n1', host: '127.0.0.1', port, ready: true };
  let now = 0;
  const monitor = new HealthMonitor({ intervalMs: 1000, failureThreshold: 1, cooldownMs: 10_000, now: () => now });
  monitor.track([node]);
  assert.deepEqual(await monitor.check([node]), [{ id: 'n1', ok: true }]);
  await new Promise((resolve) => server.close(resolve));
  now += 1001;
  await monitor.check([node]);
  assert.equal(node.ready, false);
  const skipped = await monitor.check([node]);
  assert.deepEqual(skipped, [], '冷却期内不再探测');
});

test('recovery flips the node back to ready', async () => {
  const node = { id: 'n2', host: '127.0.0.1', port: 9, ready: true };
  let now = 0;
  const flags = [];
  const monitor = new HealthMonitor({ intervalMs: 10, failureThreshold: 1, cooldownMs: 10, now: () => now,
    probe: async () => flags.shift() ?? true });
  monitor.track([node]);
  flags.push(false, true);
  now += 11;
  await monitor.check([node]);
  assert.equal(node.ready, false);
  now += 11;
  await monitor.check([node]);
  assert.equal(node.ready, true);
});
