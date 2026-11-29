// 内核进程监管：下载校验之后才允许启动；就绪靠 TCP 探测；空闲回收。
//
// 只负责“进程活着、端口在听、用完停掉”。代理订阅的下载/解包由
// `extensions/subscriptions` 完成，本模块不联网、不执行 shell、不读凭据。
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readFileSync, statSync } from 'node:fs';
import { probeTcp } from './health.mjs';

const MAX_ARTIFACT = 256 * 1024 * 1024;

function hashFile(path) {
  const size = statSync(path).size;
  if (size > MAX_ARTIFACT) throw new Error('artifact too large');
  const digest = createHash('sha256');
  digest.update(readFileSync(path));
  return digest.digest('hex');
}

const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

export class Kernels {
  constructor(config, { spawnProcess = spawn, probe = probeTcp, onReady = () => {} } = {}) {
    this.defs = new Map((config.kernels ?? []).map((item) => [item.id, item]));
    this.spawnProcess = spawnProcess;
    this.probe = probe;
    this.onReady = onReady;
    this.state = new Map();
  }

  _state(id) {
    if (!this.state.has(id)) {
      this.state.set(id, { child: null, starting: null, ready: false, failed: false, idle: null });
    }
    return this.state.get(id);
  }

  async _waitReady(kernel, timeoutMs) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      if (await this.probe(kernel.host ?? '127.0.0.1', kernel.port, 500)) return true;
      await wait(50);
    }
    return false;
  }

  async ensure(id) {
    const kernel = this.defs.get(id);
    if (!kernel) return false;
    const state = this._state(id);
    if (state.ready) return true;
    if (state.starting) return state.starting;
    if (state.failed) return false;
    state.starting = (async () => {
      try {
        if (kernel.artifact) {
          if (typeof kernel.sha256 !== 'string' || !/^[0-9a-f]{64}$/.test(kernel.sha256)) {
            throw new Error('kernel sha256 missing');
          }
          if (hashFile(kernel.artifact) !== kernel.sha256) throw new Error('kernel hash mismatch');
        }
        const child = this.spawnProcess(kernel.command, kernel.args ?? [], {
          cwd: kernel.cwd, shell: false, windowsHide: true, stdio: 'ignore',
        });
        state.child = child;
        child.once?.('exit', () => {
          state.child = null;
          state.ready = false;
          // 主动回收不算失败，下一次 ensure 仍可重新拉起。
          state.failed = !state.stopping;
          state.stopping = false;
          this.onReady(id, false);
        });
        const ok = await this._waitReady(kernel, kernel.startTimeoutMs ?? 5000);
        if (!ok) throw new Error('kernel not listening');
        state.ready = true;
        state.failed = false;
        this.onReady(id, true);
        return true;
      } catch {
        state.failed = true;
        state.ready = false;
        if (state.child) { try { state.child.kill(); } catch { /* already gone */ } }
        state.child = null;
        this.onReady(id, false);
        return false;
      } finally {
        state.starting = null;
      }
    })();
    return state.starting;
  }

  // 真实请求使用期间不回收；每次使用重置空闲计时。
  touch(id) {
    const kernel = this.defs.get(id);
    const state = this._state(id);
    if (!kernel || !state.ready) return;
    if (state.idle) clearTimeout(state.idle);
    state.idle = setTimeout(() => this.stop(id), kernel.idleMs ?? 900_000);
    state.idle.unref?.();
  }

  stop(id) {
    const state = this._state(id);
    if (state.idle) clearTimeout(state.idle);
    state.idle = null;
    const child = state.child;
    state.child = null;
    state.ready = false;
    this.onReady(id, false);
    if (!child) return;
    state.stopping = true;
    try { child.kill('SIGTERM'); } catch { /* already gone */ }
    const timer = setTimeout(() => { try { child.kill('SIGKILL'); } catch { /* already gone */ } }, 3000);
    timer.unref?.();
  }

  stopAll() {
    for (const id of this.defs.keys()) this.stop(id);
  }

  stats() {
    return {
      kernels: [...this.defs.keys()].filter((id) => this._state(id).ready).length,
      failed: [...this.defs.keys()].filter((id) => this._state(id).failed).length,
    };
  }
}