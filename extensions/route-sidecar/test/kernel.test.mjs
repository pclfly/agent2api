import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdtempSync, writeFileSync } from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { Kernels } from '../kernel.mjs';
import { probeTcp } from '../health.mjs';

const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function freePort() {
  const server = net.createServer();
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  await new Promise((resolve) => server.close(resolve));
  return port;
}

function artifact() {
  const dir = mkdtempSync(path.join(os.tmpdir(), 'route-kernel-'));
  const file = path.join(dir, 'kernel.bin');
  const bytes = Buffer.from('synthetic kernel bytes');
  writeFileSync(file, bytes);
  return { file, sha256: createHash('sha256').update(bytes).digest('hex') };
}

test('starts a verified kernel, waits for the port, and stops it when idle', async () => {
  const port = await freePort();
  const file = artifact();
  const kernels = new Kernels({
    kernels: [{
      id: 'k1', command: process.execPath,
      args: ['-e', `require('net').createServer(s=>s.end()).listen(${port},'127.0.0.1')`],
      port, artifact: file.file, sha256: file.sha256, idleMs: 200, startTimeoutMs: 5000,
    }],
  });
  assert.equal(await kernels.ensure('k1'), true);
  assert.equal(await probeTcp('127.0.0.1', port), true);
  kernels.touch('k1');
  await wait(500);
  assert.equal(await probeTcp('127.0.0.1', port), false, '空闲后应停止');
  // 主动停止不是失败：可以再次拉起。
  assert.equal(await kernels.ensure('k1'), true);
  kernels.stopAll();
  await wait(200);
});

test('hash mismatch refuses to spawn', async () => {
  const port = await freePort();
  const file = artifact();
  let spawned = 0;
  const kernels = new Kernels({
    kernels: [{
      id: 'k2', command: process.execPath, args: ['-e', 'process.exit(0)'], port,
      artifact: file.file, sha256: '0'.repeat(64), startTimeoutMs: 500,
    }],
  }, { spawnProcess: (...args) => { spawned += 1; return { kill() {} }; } });
  assert.equal(await kernels.ensure('k2'), false);
  assert.equal(spawned, 0, '校验失败不得启动进程');
  assert.equal(kernels.stats().failed, 1);
});

test('a kernel that never listens is reported failed and killed', async () => {
  const port = await freePort();
  const kernels = new Kernels({
    kernels: [{
      id: 'k3', command: process.execPath, args: ['-e', 'setTimeout(()=>{}, 5000)'],
      port, startTimeoutMs: 300,
    }],
  });
  assert.equal(await kernels.ensure('k3'), false);
  assert.equal(kernels.stats().failed, 1);
  kernels.stopAll();
});
