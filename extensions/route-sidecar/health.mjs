// 节点健康探测：只做 TCP 就绪检查，不发送推理请求、不绕过第一跳。
//
// 语义与本地 `proxy_rotate/probe.rs` 对齐：连续失败达到阈值才标记不可用，
// 成功后立即恢复；失败节点进入冷却，避免每轮都打同一个坏节点。探测结果只
// 改变候选的 `ready`，不影响 sidecar 的排序与预算。
import net from 'node:net';

export function probeTcp(host, port, timeoutMs = 800) {
  return new Promise((resolve) => {
    const socket = net.connect({ host, port });
    const finish = (ok) => {
      socket.removeAllListeners();
      socket.destroy();
      resolve(ok);
    };
    socket.setTimeout(timeoutMs);
    socket.once('connect', () => finish(true));
    socket.once('timeout', () => finish(false));
    socket.once('error', () => finish(false));
  });
}

export class HealthMonitor {
  constructor({ intervalMs = 30_000, timeoutMs = 800, failureThreshold = 2, cooldownMs = 60_000, now = () => Date.now(), probe = probeTcp } = {}) {
    this.intervalMs = intervalMs;
    this.timeoutMs = timeoutMs;
    this.failureThreshold = failureThreshold;
    this.cooldownMs = cooldownMs;
    this.now = now;
    this.probe = probe;
    this.state = new Map();
    this.timer = null;
  }

  track(nodes) {
    for (const node of nodes) {
      if (!this.state.has(node.id)) {
        this.state.set(node.id, { failures: 0, healthy: true, nextProbe: 0 });
      }
    }
  }

  async check(nodes) {
    const now = this.now();
    const due = nodes.filter((node) => (this.state.get(node.id)?.nextProbe ?? 0) <= now);
    const results = await Promise.all(due.map(async (node) => ({
      node, ok: await this.probe(node.host, node.port, this.timeoutMs),
    })));
    for (const { node, ok } of results) {
      const state = this.state.get(node.id);
      if (!state) continue;
      if (ok) {
        state.failures = 0;
        state.healthy = true;
        state.nextProbe = now + this.intervalMs;
        node.ready = true;
      } else {
        state.failures += 1;
        if (state.failures >= this.failureThreshold) {
          state.healthy = false;
          node.ready = false;
          state.nextProbe = now + this.cooldownMs;
        } else {
          state.nextProbe = now + this.intervalMs;
        }
      }
    }
    return results.map(({ node, ok }) => ({ id: node.id, ok }));
  }

  start(nodes) {
    this.track(nodes);
    const tick = () => { this.check(nodes).catch(() => {}); };
    tick();
    this.timer = setInterval(tick, this.intervalMs);
    this.timer.unref?.();
    return this;
  }

  stop() {
    if (this.timer) clearInterval(this.timer);
    this.timer = null;
  }
}