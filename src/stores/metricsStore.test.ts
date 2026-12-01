// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ServerMetrics } from "../types";
import { aggregatePoints, normalizeHistory } from "../lib/metricsHistory";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
const now = new Date("2026-12-01T12:00:00Z").getTime();
const raw = (timestamp: number, extra: Record<string, unknown> = {}) => ({
  serverId: "s", timestamp, cpu: 20, cpuPercent: 20, ram: 30, ramPercent: 30,
  disk: 40, diskPercent: 40, rxBytes: 100, txBytes: 200, totalRxBytes: 100,
  totalTxBytes: 200, totalTrafficBytes: 300, isOnline: true, pingMs: 12,
  loadAverage: [1, 2, 3] as [number, number, number], ...extra,
});
const metrics = (timestamp: number, extra: Record<string, unknown> = {}) => ({
  ...raw(timestamp, extra), timestamp: new Date(timestamp).toISOString(),
  ramUsedMb: 3, ramTotalMb: 10, diskUsed: "4G", diskTotal: "10G", uptimeSec: 10, uptime: "10s",
}) as ServerMetrics;
const deferred = <T>() => {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
};
const fresh = async () => (await import("./metricsStore")).useMetricsStore;

beforeEach(() => {
  vi.resetModules(); invoke.mockReset(); window.localStorage.clear();
  vi.spyOn(Date, "now").mockReturnValue(now);
});

describe("metrics cache transport", () => {
  it("shares an in-flight load, then requests only newer data and keeps unchanged references", async () => {
    const pending = deferred<Record<string, unknown>>();
    invoke.mockReturnValueOnce(pending.promise).mockResolvedValueOnce({});
    const store = await fresh();
    const first = store.getState().loadMetricsCache();
    const duplicate = store.getState().loadMetricsCache();
    expect(invoke).toHaveBeenCalledTimes(1);
    pending.resolve({ s: [raw(now - 10000)] });
    await Promise.all([first, duplicate]);
    const history = store.getState().historyByServer.s;
    const latest = store.getState().metricsByServer.s;
    await store.getState().loadMetricsCache();
    expect(invoke).toHaveBeenLastCalledWith("load_metrics_cache", { since: { s: now - 10000 } });
    expect(store.getState().historyByServer.s).toBe(history);
    expect(store.getState().metricsByServer.s).toBe(latest);
  });

  it("clears a failed baseline load so the next attempt can succeed", async () => {
    invoke.mockRejectedValueOnce(new Error("unavailable")).mockResolvedValueOnce({ s: [raw(now)] });
    const store = await fresh();
    await store.getState().loadMetricsCache();
    await store.getState().loadMetricsCache();
    expect(store.getState().historyByServer.s).toHaveLength(1);
    expect(invoke).toHaveBeenLastCalledWith("load_metrics_cache");
  });

  it("unions a late baseline and live history even when the baseline has more points", async () => {
    const baseline = deferred<Record<string, unknown>>();
    invoke.mockImplementation((command: string) => command === "load_metrics_cache" ? baseline.promise :
      Promise.resolve(command === "get_metrics" ? metrics(now, { totalRxBytes: 500 }) : undefined));
    const store = await fresh();
    const loading = store.getState().loadMetricsCache();
    await store.getState().fetchMetrics("s");
    baseline.resolve({ s: [raw(now - 20000), raw(now - 10000), raw(now, { totalRxBytes: 400 })] });
    await loading;
    expect(store.getState().historyByServer.s.map((p) => p.timestamp)).toEqual([now - 20000, now - 10000, now]);
    expect(store.getState().historyByServer.s.slice(-1)[0]?.totalRxBytes).toBe(500);
    expect(store.getState().metricsByServer.s.totalRxBytes).toBe(500);
  });

  it("merges backfill between existing points, recalculates adjacent rates and preserves other histories", async () => {
    invoke.mockResolvedValueOnce({ s: [raw(now - 20000), raw(now, { totalRxBytes: 500 })], other: [raw(now)] })
      .mockResolvedValueOnce({ s: [raw(now - 10000, { totalRxBytes: 200 }), raw(now + 10000, { totalRxBytes: 800 })] });
    const store = await fresh();
    await store.getState().loadMetricsCache();
    const other = store.getState().historyByServer.other;
    await store.getState().loadMetricsCache();
    expect(store.getState().historyByServer.s.map((p) => p.rxRateBps)).toEqual([0, 10, 30, 30]);
    expect(store.getState().historyByServer.other).toBe(other);
  });

  it("persists one new sample, retaining a failed append for retry without serializing other histories", async () => {
    const payloads: unknown[] = [];
    let writes = 0;
    invoke.mockImplementation((command: string, args?: unknown) => {
      if (command === "load_metrics_cache") return Promise.resolve({ s: [raw(now - 10000)], other: [raw(now - 10000)] });
      if (command === "get_metrics") return Promise.resolve(metrics(now));
      if (command === "append_metrics_cache") {
        payloads.push(args); return ++writes === 1 ? Promise.reject(new Error("disk busy")) : Promise.resolve();
      }
      throw new Error(`Unexpected command ${command}`);
    });
    const store = await fresh();
    await store.getState().loadMetricsCache();
    await store.getState().fetchMetrics("s");
    await store.getState().loadMetricsCache();
    expect(payloads).toHaveLength(2);
    for (const payload of payloads) {
      const cache = (payload as { cache: Record<string, { timestamp: number }[]> }).cache;
      expect(Object.keys(cache)).toEqual(["s"]);
      expect(cache.s.map((p) => p.timestamp)).toEqual([now]);
    }
    expect(store.getState().historyByServer.s).toHaveLength(2);
  });

  it("serializes durable writes and drains samples collected while another write is pending", async () => {
    const disk = deferred<void>();
    const payloads: { cache: Record<string, { timestamp: number }[]> }[] = [];
    let activeWrites = 0;
    let maxWrites = 0;
    invoke.mockImplementation((command: string, args?: { serverId?: string; cache?: Record<string, { timestamp: number }[]> }) => {
      if (command === "get_metrics") return Promise.resolve({ ...metrics(now), serverId: args?.serverId });
      if (command === "append_metrics_cache") {
        payloads.push(args as { cache: Record<string, { timestamp: number }[]> });
        activeWrites++; maxWrites = Math.max(maxWrites, activeWrites);
        return (payloads.length === 1 ? disk.promise : Promise.resolve()).finally(() => { activeWrites--; });
      }
      return Promise.resolve({});
    });
    const store = await fresh();
    const first = store.getState().fetchMetrics("a");
    const second = store.getState().fetchMetrics("b");
    await vi.waitFor(() => expect(store.getState().historyByServer.b).toHaveLength(1));
    disk.resolve(); await Promise.all([first, second]);
    expect(maxWrites).toBe(1);
    expect(payloads.map((payload) => Object.keys(payload.cache))).toEqual([["a"], ["b"]]);
    expect(store.getState().isPollingServer("a")).toBe(false);
    expect(store.getState().isPollingServer("b")).toBe(false);
  });

  it("loads a checkpoint spanning the old cursor after a long hidden interval and advances to its true endpoint", async () => {
    const bucket = now - 8 * 86400000;
    const source = normalizeHistory("s", [raw(bucket + 60000), raw(bucket + 120000, { isOnline: false, totalRxBytes: 250 })]);
    const partial = aggregatePoints(source.slice(0, 1), 300000);
    const checkpoint = aggregatePoints(source, 300000);
    invoke.mockResolvedValueOnce({ s: partial }).mockResolvedValueOnce({ s: checkpoint }).mockResolvedValueOnce({});
    const store = await fresh();
    await store.getState().loadMetricsCache();
    await store.getState().loadMetricsCache();
    expect(invoke).toHaveBeenLastCalledWith("load_metrics_cache", { since: { s: bucket + 60000 } });
    expect(store.getState().getUptimeForRange("s", "all")).toEqual({ percent: 50, offlineEvents: 1, totalPoints: 2 });
    expect(store.getState().historyByServer.s[0].totalRxBytes).toBe(250);
    const history = store.getState().historyByServer.s;
    await store.getState().loadMetricsCache();
    expect(invoke).toHaveBeenLastCalledWith("load_metrics_cache", { since: { s: bucket + 120000 } });
    expect(store.getState().historyByServer.s).toBe(history);
  });

  it("expires retained data even when a later delta is empty", async () => {
    invoke.mockResolvedValueOnce({ s: [raw(now - 729 * 86400000)] }).mockResolvedValueOnce({});
    const store = await fresh(); await store.getState().loadMetricsCache();
    vi.mocked(Date.now).mockReturnValue(now + 2 * 86400000);
    await store.getState().loadMetricsCache();
    expect(store.getState().historyByServer.s).toEqual([]);
    expect(store.getState().metricsByServer.s).toBeUndefined();
  });

  it("records confirmed offline samples with zero transfer rates and releases polling after stale responses", async () => {
    invoke.mockImplementation((command: string) => Promise.resolve(command === "load_metrics_cache"
      ? { s: [raw(now - 10000)] } : command === "get_metrics"
        ? metrics(now, { isOnline: false, totalRxBytes: 500 }) : undefined));
    const store = await fresh(); await store.getState().loadMetricsCache();
    await store.getState().fetchMetrics("s");
    await store.getState().fetchMetrics("s");
    await store.getState().fetchMetrics("s");
    const history = store.getState().historyByServer.s;
    expect(history).toHaveLength(2);
    expect(history[1].isOnline).toBe(false);
    expect(history[1].rxRateBps).toBe(0);
    expect(store.getState().isPollingServer("s")).toBe(false);
  });

  it("never formats dates for stored samples", async () => {
    const formatted = vi.spyOn(Date.prototype, "toLocaleTimeString");
    invoke.mockResolvedValueOnce({ s: [raw(now - 10000)] }).mockResolvedValueOnce(metrics(now)).mockResolvedValue(undefined);
    const store = await fresh();
    await store.getState().loadMetricsCache(); await store.getState().fetchMetrics("s");
    expect(formatted).not.toHaveBeenCalled();
  });
});

describe("retention and graph data", () => {
  it("drops only history beyond two years and preserves aggregate offline events, counters and rates", async () => {
    const day = 86400000;
    invoke.mockResolvedValue({ s: [raw(now - 731 * day),
      raw(now - 400 * day, { isOnline: false, offlineEvents: 3, rxRateBps: 5, totalRxBytes: 700 }),
      raw(now - 400 * day + 1000, { isOnline: true, offlineEvents: 2, rxRateBps: 20, totalRxBytes: 800 }),
      raw(now)] });
    const store = await fresh(); await store.getState().loadMetricsCache();
    const history = store.getState().historyByServer.s;
    expect(history).toHaveLength(2);
    expect(history[0].offlineEvents).toBe(5);
    expect(history[0].rxRateBps).toBe(20);
    expect(history[0].totalRxBytes).toBe(800);
    expect(store.getState().getUptimeForRange("s", "all").offlineEvents).toBe(5);
  });

  it("never returns more than 800 chart points even at unfavorable time bucket boundaries", async () => {
    invoke.mockResolvedValue({ s: Array.from({ length: 1601 }, (_, i) => raw(now - 1600 * 60000 + i * 60000)) });
    const store = await fresh(); await store.getState().loadMetricsCache();
    const chart = store.getState().getMetricsForRange("s", "all");
    expect(chart.length).toBeLessThanOrEqual(800);
    expect(chart.slice(-1)[0]?.totalRxBytes).toBe(100);
  });
});
