import { invoke } from "@tauri-apps/api/core";
import { create } from "zustand";
import type { MetricPoint, MetricsRange, ServerMetrics } from "../types";

import {
  appendHistoryPoint, applyRetention, buildOfflinePoint, buildPoint, downsampleForRender,
  filterRange, lastTimestamp, mergeHistories, normalizeHistory, pointToMetrics, summarizeUptime,
  type UptimeSummary,
} from "../lib/metricsHistory";

interface MetricsState {
  metricsByServer: Record<string, ServerMetrics>;
  historyByServer: Record<string, MetricPoint[]>;
  selectedRange: MetricsRange;
  pollIntervalSec: number;
  pollingServers: Set<string>;
  errorByServer: Record<string, string>;
  offlineStrikesByServer: Record<string, number>;
  setPollInterval: (seconds: number) => void;
  setSelectedRange: (range: MetricsRange) => void;
  loadMetricsCache: () => Promise<void>;
  fetchMetrics: (serverId: string) => Promise<void>;
  isPollingServer: (serverId: string) => boolean;
  clearMetricsError: (serverId: string) => void;
  getMetricsForRange: (serverId: string, range?: MetricsRange) => MetricPoint[];
  getUptimeForRange: (serverId: string, range?: MetricsRange) => UptimeSummary;
  getCurrentPing: (serverId: string) => number | null;
}

const RANGE_STORAGE_KEY = "nodenet:metrics-range";
let baselineLoaded = false;
let loadInFlight: Promise<void> | undefined;
const cacheCursors: Record<string, number> = {};
let pendingWrites: Record<string, MetricPoint[]> = {};
let writeInFlight: Promise<void> | undefined;

// Serialize incremental durable appends. Failed batches stay in memory and are
// retried by the next fetch/load; persistence errors never create offline data.
const flushPending = (): Promise<void> => {
  if (writeInFlight) return writeInFlight;
  if (!Object.keys(pendingWrites).length) return Promise.resolve();
  writeInFlight = (async () => {
    while (Object.keys(pendingWrites).length) {
      const batch = pendingWrites;
      pendingWrites = {};
      try {
        await invoke("append_metrics_cache", { cache: batch });
      } catch {
        for (const [serverId, points] of Object.entries(batch)) {
          pendingWrites[serverId] = [...points, ...(pendingWrites[serverId] ?? [])];
        }
        break;
      }
    }
  })().finally(() => { writeInFlight = undefined; });
  return writeInFlight;
};
const persistPoint = (serverId: string, point: MetricPoint) => {
  (pendingWrites[serverId] ??= []).push(point);
  return flushPending();
};

const selectedRangeFromStorage = (): MetricsRange => {
  const raw = window.localStorage.getItem(RANGE_STORAGE_KEY);
  return raw === "all" || raw === "1d" || raw === "1w" || raw === "1m" || raw === "1y"
    ? raw
    : "1d";
};

export const useMetricsStore = create<MetricsState>((set, get) => ({
  metricsByServer: {},
  historyByServer: {},
  selectedRange: selectedRangeFromStorage(),
  pollIntervalSec: 10,
  pollingServers: new Set<string>(),
  errorByServer: {},
  offlineStrikesByServer: {},

  setPollInterval: (seconds) =>
    set({ pollIntervalSec: Math.max(2, Math.round(seconds)) }),

  setSelectedRange: (range) => {
    window.localStorage.setItem(RANGE_STORAGE_KEY, range);
    set({ selectedRange: range });
  },

  loadMetricsCache: () => {
    if (loadInFlight) return loadInFlight;
    loadInFlight = (async () => {
      const persistence = flushPending();
      try {
        const rawCache = baselineLoaded
          ? await invoke<Record<string, unknown>>("load_metrics_cache", { since: { ...cacheCursors } })
          : await invoke<Record<string, unknown>>("load_metrics_cache");
        // Read current state after IPC resolves: live samples collected during a
        // baseline load must remain the primary side of this sorted union.
        const current = get();
        let historyByServer = current.historyByServer;
        let metricsByServer = current.metricsByServer;
        for (const serverId of new Set([...Object.keys(current.historyByServer), ...Object.keys(rawCache)])) {
          const incoming = normalizeHistory(serverId, rawCache[serverId]);
          if (incoming.length) cacheCursors[serverId] = Math.max(cacheCursors[serverId] ?? 0, lastTimestamp(incoming[incoming.length - 1]));
          const existing = current.historyByServer[serverId] ?? [];
          const merged = mergeHistories(existing, incoming);
          const history = applyRetention(merged);
          if (history === existing) continue;
          if (historyByServer === current.historyByServer) historyByServer = { ...historyByServer };
          historyByServer[serverId] = history;
          const latest = history[history.length - 1];
          if (latest && latest !== existing[existing.length - 1]) {
            if (metricsByServer === current.metricsByServer) metricsByServer = { ...metricsByServer };
            metricsByServer[serverId] = pointToMetrics(latest);
          } else if (!latest && metricsByServer[serverId]) {
            if (metricsByServer === current.metricsByServer) metricsByServer = { ...metricsByServer };
            delete metricsByServer[serverId];
          }
        }
        baselineLoaded = true;
        if (historyByServer !== current.historyByServer) set({ historyByServer, metricsByServer });
      } catch {
        // Keep the cache and the baseline/delta cursor on a transient failure.
      }
      await persistence;
    })().finally(() => { loadInFlight = undefined; });
    return loadInFlight;
  },

  fetchMetrics: async (serverId) => {
    if (get().pollingServers.has(serverId)) {
      return;
    }

    set((state) => {
      const pollingServers = new Set(state.pollingServers);
      pollingServers.add(serverId);
      return { pollingServers };
    });

    try {
      const metrics = await invoke<ServerMetrics>("get_metrics", { serverId });
      const previousHistory = get().historyByServer[serverId] ?? [];
      const previousPoint = previousHistory[previousHistory.length - 1];
      const offlineStrikes = get().offlineStrikesByServer[serverId] ?? 0;
      if (metrics.isOnline === false && previousPoint?.isOnline && offlineStrikes < 1) {
        set((state) => ({
          errorByServer: {
            ...state.errorByServer,
            [serverId]: "",
          },
          offlineStrikesByServer: {
            ...state.offlineStrikesByServer,
            [serverId]: offlineStrikes + 1,
          },
        }));
        return;
      }
      const point = buildPoint(metrics, previousPoint);
      if (previousPoint && point.timestamp <= previousPoint.timestamp) {
        return;
      }
      const history = appendHistoryPoint(previousHistory, [point]);

      set((state) => ({
        metricsByServer: {
          ...state.metricsByServer,
          [serverId]: metrics,
        },
        historyByServer: {
          ...state.historyByServer,
          [serverId]: history,
        },
        errorByServer: {
          ...state.errorByServer,
          [serverId]: "",
        },
        offlineStrikesByServer: {
          ...state.offlineStrikesByServer,
          [serverId]: metrics.isOnline === false ? offlineStrikes + 1 : 0,
        },
      }));
      await persistPoint(serverId, point);
    } catch (error) {
      const previousHistory = get().historyByServer[serverId] ?? [];
      const previousPoint = previousHistory[previousHistory.length - 1];
      const offlineStrikes = get().offlineStrikesByServer[serverId] ?? 0;
      if (previousPoint?.isOnline && offlineStrikes < 1) {
        set((state) => ({
          errorByServer: {
            ...state.errorByServer,
            [serverId]: "",
          },
          offlineStrikesByServer: {
            ...state.offlineStrikesByServer,
            [serverId]: offlineStrikes + 1,
          },
        }));
        return;
      }
      const offlinePoint = buildOfflinePoint(serverId, previousPoint);
      if (previousPoint && offlinePoint.timestamp <= previousPoint.timestamp) {
        return;
      }
      const history = appendHistoryPoint(previousHistory, [offlinePoint]);
      const historyByServer = {
        ...get().historyByServer,
        [serverId]: history,
      };

      set((state) => ({
        metricsByServer: {
          ...state.metricsByServer,
          [serverId]: pointToMetrics(offlinePoint),
        },
        historyByServer,
        errorByServer: {
          ...state.errorByServer,
          [serverId]: error instanceof Error ? error.message : String(error),
        },
        offlineStrikesByServer: {
          ...state.offlineStrikesByServer,
          [serverId]: offlineStrikes + 1,
        },
      }));
      await persistPoint(serverId, offlinePoint);
    } finally {
      // Single cleanup point: handles all return paths including stale-timestamp early returns.
      set((state) => ({
        pollingServers: withoutServer(state.pollingServers, serverId),
      }));
    }
  },

  isPollingServer: (serverId) => get().pollingServers.has(serverId),

  clearMetricsError: (serverId) =>
    set((state) => ({
      errorByServer: {
        ...state.errorByServer,
        [serverId]: "",
      },
    })),

  getMetricsForRange: (serverId, range) => {
    const selectedRange = range ?? get().selectedRange;
    return downsampleForRender(filterRange(get().historyByServer[serverId] ?? [], selectedRange));
  },

  getUptimeForRange: (serverId, range) => {
    const selectedRange = range ?? get().selectedRange;
    return summarizeUptime(filterRange(get().historyByServer[serverId] ?? [], selectedRange));
  },

  getCurrentPing: (serverId) => {
    const history = get().historyByServer[serverId] ?? [];
    const latest = history[history.length - 1];
    return latest?.pingMs ?? null;
  },
}));

const withoutServer = (current: Set<string>, serverId: string) => {
  const next = new Set(current);
  next.delete(serverId);
  return next;
};
