import type { MetricPoint, MetricsRange, ServerMetrics } from "../types";

export interface UptimeSummary {
  percent: number | null;
  offlineEvents: number;
  totalPoints: number;
}

// Persisted with aggregates so later retention tiers can combine them without
// losing sample weights, offline transitions, or average transfer rates.
interface Aggregation {
  count: number;
  onlineCount: number;
  firstOnline: boolean;
  lastOnline: boolean;
  sums: number[];
  pingSum: number;
  pingCount: number;
  throughTimestamp?: number;
}
type HistoryPoint = MetricPoint & { aggregation?: Aggregation };
const AVERAGE_KEYS = ["cpu", "ram", "disk", "cpuPercent", "ramPercent", "diskPercent", "rxRateBps", "txRateBps"] as const;
const validAggregation = (value: unknown): value is Aggregation => {
  if (!value || typeof value !== "object") return false;
  const item = value as Aggregation;
  return Number.isFinite(item.count) && item.count > 0 &&
    Number.isFinite(item.onlineCount) && item.onlineCount >= 0 && item.onlineCount <= item.count &&
    typeof item.firstOnline === "boolean" && typeof item.lastOnline === "boolean" &&
    Array.isArray(item.sums) && item.sums.length === AVERAGE_KEYS.length && item.sums.every(Number.isFinite) &&
    Number.isFinite(item.pingSum) && Number.isFinite(item.pingCount) && item.pingCount >= 0 &&
    (item.throughTimestamp === undefined || Number.isFinite(item.throughTimestamp));
};

export const DAY_MS = 86_400_000;
const MAX_HISTORY_MS = 2 * 365 * DAY_MS;
const RANGE_MS: Record<Exclude<MetricsRange, "all">, number> = {
  "1d": DAY_MS,
  "1w": 7 * DAY_MS,
  "1m": 30 * DAY_MS,
  "1y": 365 * DAY_MS,
};
const MAX_RENDER_POINTS = 800;

const numberOr = (value: unknown, fallback: unknown = 0) => {
  const number = typeof value === "number" ? value : Number(value);
  if (Number.isFinite(number)) return number;

  const fallbackNumber = typeof fallback === "number" ? fallback : Number(fallback);
  return Number.isFinite(fallbackNumber) ? fallbackNumber : 0;
};

const parseTimestamp = (value: unknown) => {
  if (typeof value === "number" && Number.isFinite(value)) {
    return value < 10_000_000_000 ? value * 1000 : value;
  }

  if (typeof value === "string") {
    const parsed = new Date(value).getTime();
    return Number.isFinite(parsed) ? parsed : Date.now();
  }

  return Date.now();
};

const roundOne = (value: number) => Math.round(value * 10) / 10;
export const lastTimestamp = (point: MetricPoint) => (point as HistoryPoint).aggregation?.throughTimestamp ?? point.timestamp;
const lastOnline = (point?: MetricPoint) => point ? (point as HistoryPoint).aggregation?.lastOnline ?? point.isOnline : false;

const readCpuLoadPercent = (item: Record<string, unknown>) =>
  roundOne(
    numberOr(
      item.cpu,
      numberOr(item.cpuPercent, numberOr(item.cpuLoad, item.cpu_load)),
    ),
  );

export const buildPoint = (
  metrics: ServerMetrics,
  previousPoint?: MetricPoint,
): MetricPoint => {
  const timestamp = parseTimestamp(metrics.timestamp);
  const totalRxBytes = numberOr(metrics.totalRxBytes, metrics.rxBytes);
  const totalTxBytes = numberOr(metrics.totalTxBytes, metrics.txBytes);
  const elapsedSeconds = previousPoint
    ? Math.max(1, (timestamp - lastTimestamp(previousPoint)) / 1000)
    : 0;

  const rxRateBps =
    metrics.isOnline !== false && lastOnline(previousPoint) && previousPoint && totalRxBytes >= previousPoint.totalRxBytes
      ? (totalRxBytes - previousPoint.totalRxBytes) / elapsedSeconds
      : 0;
  const txRateBps =
    metrics.isOnline !== false && lastOnline(previousPoint) && previousPoint && totalTxBytes >= previousPoint.totalTxBytes
      ? (totalTxBytes - previousPoint.totalTxBytes) / elapsedSeconds
      : 0;

  return {
    serverId: metrics.serverId,
    timestamp,
    label: "",
    cpu: roundOne(numberOr(metrics.cpuPercent)),
    ram: roundOne(numberOr(metrics.ramPercent)),
    disk: roundOne(numberOr(metrics.diskPercent)),
    rxRateBps,
    txRateBps,
    totalRxBytes,
    totalTxBytes,
    totalTrafficBytes: numberOr(metrics.totalTrafficBytes, totalRxBytes + totalTxBytes),
    pingMs:
      typeof metrics.pingMs === "number" && Number.isFinite(metrics.pingMs)
        ? roundOne(metrics.pingMs)
        : null,
    isOnline: metrics.isOnline ?? true,
    cpuPercent: roundOne(numberOr(metrics.cpuPercent)),
    ramUsedMb: numberOr(metrics.ramUsedMb),
    ramTotalMb: numberOr(metrics.ramTotalMb),
    ramPercent: roundOne(numberOr(metrics.ramPercent)),
    diskUsed: metrics.diskUsed ?? "--",
    diskTotal: metrics.diskTotal ?? "--",
    diskPercent: roundOne(numberOr(metrics.diskPercent)),
    loadAverage: metrics.loadAverage ?? [0, 0, 0],
    uptimeSec: numberOr(metrics.uptimeSec),
    uptime: metrics.uptime ?? "--",
    rxBytes: totalRxBytes,
    txBytes: totalTxBytes,
  };
};

export const buildOfflinePoint = (serverId: string, previousPoint?: MetricPoint): MetricPoint => {
  const timestamp = Date.now();
  const totalRxBytes = previousPoint?.totalRxBytes ?? 0;
  const totalTxBytes = previousPoint?.totalTxBytes ?? 0;

  return {
    serverId,
    timestamp,
    label: "",
    cpu: 0,
    ram: 0,
    disk: 0,
    rxRateBps: 0,
    txRateBps: 0,
    totalRxBytes,
    totalTxBytes,
    totalTrafficBytes: totalRxBytes + totalTxBytes,
    pingMs: null,
    isOnline: false,
    cpuPercent: 0,
    ramUsedMb: 0,
    ramTotalMb: 0,
    ramPercent: 0,
    diskUsed: previousPoint?.diskUsed ?? "--",
    diskTotal: previousPoint?.diskTotal ?? "--",
    diskPercent: 0,
    loadAverage: [0, 0, 0],
    uptimeSec: 0,
    uptime: "Offline",
    rxBytes: totalRxBytes,
    txBytes: totalTxBytes,
  };
};

const normalizePoint = (serverId: string, raw: unknown): MetricPoint | null => {
  if (!raw || typeof raw !== "object") return null;
  const item = raw as Record<string, unknown>;
  const timestamp = parseTimestamp(item.timestamp);
  const cpu = readCpuLoadPercent(item);
  const ram = roundOne(numberOr(item.ram, item.ramPercent));
  const disk = roundOne(numberOr(item.disk, item.diskPercent));
  const totalRxBytes = numberOr(item.totalRxBytes, item.rxBytes);
  const totalTxBytes = numberOr(item.totalTxBytes, item.txBytes);
  const pingMs = typeof item.pingMs === "number" && Number.isFinite(item.pingMs)
    ? roundOne(item.pingMs)
    : null;

  const point: HistoryPoint = {
    serverId: String(item.serverId ?? serverId),
    timestamp,
    label: "",
    cpu,
    ram,
    disk,
    rxRateBps: 0,
    txRateBps: 0,
    totalRxBytes,
    totalTxBytes,
    totalTrafficBytes: numberOr(item.totalTrafficBytes, totalRxBytes + totalTxBytes),
    pingMs,
    isOnline: typeof item.isOnline === "boolean" ? item.isOnline : true,
    cpuPercent: cpu,
    ramUsedMb: numberOr(item.ramUsedMb),
    ramTotalMb: numberOr(item.ramTotalMb),
    ramPercent: ram,
    diskUsed: typeof item.diskUsed === "string" ? item.diskUsed : "--",
    diskTotal: typeof item.diskTotal === "string" ? item.diskTotal : "--",
    diskPercent: disk,
    loadAverage: Array.isArray(item.loadAverage)
      ? [
          numberOr(item.loadAverage[0]),
          numberOr(item.loadAverage[1]),
          numberOr(item.loadAverage[2]),
        ]
      : [0, 0, 0],
    uptimeSec: numberOr(item.uptimeSec),
    uptime: typeof item.uptime === "string" ? item.uptime : "--",
    rxBytes: totalRxBytes,
    txBytes: totalTxBytes,
  };

  if (typeof item.offlineEvents === "number" && Number.isFinite(item.offlineEvents)) {
    point.offlineEvents = Math.max(0, item.offlineEvents);
    // Aggregated rates are averages, not deltas between bucket-end counters.
    point.rxRateBps = numberOr(item.rxRateBps);
    point.txRateBps = numberOr(item.txRateBps);
  }
  if (validAggregation(item.aggregation)) point.aggregation = item.aggregation;

  return point;
};

export const normalizeHistory = (serverId: string, rawHistory: unknown): MetricPoint[] => {
  if (!Array.isArray(rawHistory)) return [];

  const points = rawHistory
    .map((point) => normalizePoint(serverId, point))
    .filter((point): point is MetricPoint => point !== null)
    .sort((a, b) => a.timestamp - b.timestamp);

  const unique = points.filter((point, index) => point.timestamp !== points[index + 1]?.timestamp);
  return unique.map((point, index) => withRates(point, unique[index - 1]));
};

const withRates = (point: MetricPoint, previous?: MetricPoint): MetricPoint => {
  if (point.offlineEvents !== undefined || (point as HistoryPoint).aggregation) return point;
  const elapsed = previous ? Math.max(1, (point.timestamp - lastTimestamp(previous)) / 1000) : 1;
  const online = point.isOnline && lastOnline(previous) && previous;
  const rxRateBps = online && point.totalRxBytes >= previous.totalRxBytes
    ? (point.totalRxBytes - previous.totalRxBytes) / elapsed : 0;
  const txRateBps = online && point.totalTxBytes >= previous.totalTxBytes
    ? (point.totalTxBytes - previous.totalTxBytes) / elapsed : 0;
  return point.rxRateBps === rxRateBps && point.txRateBps === txRateBps ? point : { ...point, rxRateBps, txRateBps };
};

const summary = (point: HistoryPoint): Aggregation => point.aggregation ?? {
  count: 1, onlineCount: point.isOnline ? 1 : 0,
  firstOnline: point.isOnline, lastOnline: point.isOnline,
  sums: AVERAGE_KEYS.map((key) => point[key]),
  pingSum: point.pingMs ?? 0, pingCount: point.pingMs === null ? 0 : 1,
};

const aggregateBucket = (points: MetricPoint[], start: number, end: number, timestamp: number): MetricPoint => {
  const first = points[start] as HistoryPoint;
  // Already compacted points retain their object identity and exact averages.
  if (end === start + 1 && first.timestamp === timestamp && first.aggregation) return first;
  const aggregation: Aggregation = {
    count: 0, onlineCount: 0, firstOnline: summary(first).firstOnline,
    lastOnline: true, sums: AVERAGE_KEYS.map(() => 0), pingSum: 0, pingCount: 0,
    throughTimestamp: lastTimestamp(points[end - 1]),
  };
  let offlineEvents = 0;
  for (let i = start; i < end; i++) {
    const point = points[i] as HistoryPoint;
    const item = summary(point);
    offlineEvents += point.offlineEvents ?? (item.firstOnline ? 0 : 1);
    if (i > start && !aggregation.lastOnline && !item.firstOnline &&
        (point.offlineEvents ?? 1) > 0) offlineEvents--;
    if (aggregation.onlineCount === 0 && item.onlineCount > 0) aggregation.sums.fill(0);
    if (item.onlineCount > 0 || aggregation.onlineCount === 0) {
      for (let key = 0; key < AVERAGE_KEYS.length; key++) aggregation.sums[key] += item.sums[key];
    }
    aggregation.count += item.count;
    aggregation.onlineCount += item.onlineCount;
    aggregation.lastOnline = item.lastOnline;
    aggregation.pingSum += item.pingSum;
    aggregation.pingCount += item.pingCount;
  }
  const last = points[end - 1];
  const result: HistoryPoint = {
    ...last, timestamp, label: "", aggregation, offlineEvents,
    isOnline: aggregation.onlineCount / aggregation.count > 0.5,
    pingMs: aggregation.pingCount > 0 ? roundOne(aggregation.pingSum / aggregation.pingCount) : null,
  };
  const weight = aggregation.onlineCount || aggregation.count;
  for (let key = 0; key < AVERAGE_KEYS.length; key++) result[AVERAGE_KEYS[key]] = roundOne(aggregation.sums[key] / weight);
  return result;
};

/** Linear bucketing of an already sorted history; no per-bucket array copies. */
export const aggregatePoints = (points: MetricPoint[], bucketMs: number): MetricPoint[] => {
  const result: MetricPoint[] = [];
  for (let start = 0; start < points.length;) {
    const timestamp = Math.floor(points[start].timestamp / bucketMs) * bucketMs;
    let end = start + 1;
    while (end < points.length && Math.floor(points[end].timestamp / bucketMs) * bucketMs === timestamp) end++;
    result.push(aggregateBucket(points, start, end, timestamp));
    start = end;
  }
  return result;
};

const isAggregate = (point: MetricPoint) => point.offlineEvents !== undefined || Boolean((point as HistoryPoint).aggregation);
const coverageEndpoint = (point: MetricPoint) => {
  const endpoint = (point as HistoryPoint).aggregation?.throughTimestamp;
  if (endpoint !== undefined || !isAggregate(point)) return endpoint ?? point.timestamp;
  const age = Date.now() - point.timestamp;
  const width = age <= 7 * DAY_MS ? 1 : age <= 30 * DAY_MS ? 300_000 : age <= 365 * DAY_MS ? 3_600_000 : DAY_MS;
  return point.timestamp + width - 1;
};
const preferCheckpoint = (existing: MetricPoint, incoming: MetricPoint) => {
  if (!isAggregate(incoming)) return existing;
  if (!isAggregate(existing)) return incoming;
  const oldThrough = coverageEndpoint(existing), newThrough = coverageEndpoint(incoming);
  if (newThrough > oldThrough || (newThrough === oldThrough && summary(incoming).count > summary(existing).count)) return incoming;
  return existing;
};

/** Sorted union, accepting more complete canonical checkpoint summaries.
 * A summary owns its covered raw interval; samples beyond its endpoint remain
 * available, including local samples collected while the checkpoint loaded.
 */
export const mergeHistories = (current: MetricPoint[], incoming: MetricPoint[]): MetricPoint[] => {
  if (incoming.length === 0) return current;
  const ordered: MetricPoint[] = [];
  let a = 0, b = 0;
  while (a < current.length || b < incoming.length) {
    if (b >= incoming.length || (a < current.length && current[a].timestamp < incoming[b].timestamp)) {
      ordered.push(current[a++]);
    } else if (a < current.length && current[a].timestamp === incoming[b].timestamp) {
      ordered.push(preferCheckpoint(current[a++], incoming[b++]));
    } else ordered.push(incoming[b++]);
  }
  const result: MetricPoint[] = [];
  let covering: MetricPoint | undefined;
  for (const point of ordered) {
    if (covering && point.timestamp <= coverageEndpoint(covering)) {
      if (!isAggregate(point) || coverageEndpoint(point) <= coverageEndpoint(covering)) continue;
    }
    if (isAggregate(point)) covering = point;
    else if (covering && point.timestamp > coverageEndpoint(covering)) covering = undefined;
    result.push(withRates(point, result[result.length - 1]));
  }
  if (result.length === current.length && result.every((point, index) => point === current[index])) return current;
  // A pure suffix preserves old retention boundaries; checkpoint replacement
  // or backfill invalidates that shortcut and is compacted once as a full union.
  const previous = retentionState.get(current);
  if (previous && incoming[0].timestamp > (current[current.length - 1]?.timestamp ?? -Infinity)) {
    retentionState.set(result, {
      ends: previous.ends,
      nextAt: Math.min(previous.nextAt, incoming[0].timestamp + 7 * DAY_MS + 1),
    });
  }
  return result;
};

const lowerBound = (points: MetricPoint[], timestamp: number, useEndpoint = false) => {
  let low = 0, high = points.length;
  while (low < high) {
    const middle = (low + high) >>> 1;
    if ((useEndpoint ? lastTimestamp(points[middle]) : points[middle].timestamp) < timestamp) low = middle + 1;
    else high = middle;
  }
  return low;
};
interface RetentionState { ends: number[]; nextAt: number }
const retentionState = new WeakMap<MetricPoint[], RetentionState>();

/** Reuse old tier prefixes and aggregate only newly migrated bucket tails. */
export const applyRetention = (history: MetricPoint[], now = Date.now()): MetricPoint[] => {
  const previous = retentionState.get(history);
  if (previous && now < previous.nextAt) return history;
  const boundaries = [
    // Daily bucket starts can precede the cutoff while their last sample is
    // still within retention. Keep the partial bucket until its endpoint ages.
    lowerBound(history, now - MAX_HISTORY_MS, true),
    lowerBound(history, now - 365 * DAY_MS),
    lowerBound(history, now - 30 * DAY_MS),
    lowerBound(history, now - 7 * DAY_MS), history.length,
  ];
  const buckets = [DAY_MS, 60 * 60_000, 5 * 60_000];
  const result: MetricPoint[] = [];
  const push = (point: MetricPoint) => {
    const last = result[result.length - 1];
    // Tier boundaries can floor to the same epoch (daily/hourly, hourly/5m).
    // Keep one weighted summary rather than duplicate keys a future merge drops.
    if (last?.timestamp === point.timestamp) {
      result[result.length - 1] = aggregateBucket([last, point], 0, 2, point.timestamp);
    } else result.push(point);
  };
  const ends: number[] = [];
  for (let tier = 0; tier < buckets.length; tier++) {
    const start = boundaries[tier], end = boundaries[tier + 1], bucket = buckets[tier];
    let reusableEnd = previous ? Math.max(start, Math.min(end, previous.ends[tier])) : start;
    // The final old bucket may gain points that just crossed the age boundary.
    if (reusableEnd > start && reusableEnd < end &&
        Math.floor(history[reusableEnd - 1].timestamp / bucket) === Math.floor(history[reusableEnd].timestamp / bucket)) reusableEnd--;
    for (let i = start; i < reusableEnd; i++) push(history[i]);
    const migrated = aggregatePoints(history.slice(reusableEnd, end), bucket);
    for (const point of migrated) push(point);
    ends.push(result.length);
  }
  for (let i = boundaries[3]; i < history.length; i++) push(history[i]);
  const retained = result.length === history.length && result.every((point, i) => point === history[i]) ? history : result;
  const tierStarts = [0, ends[0], ends[1], ends[2]];
  const tierAges = [MAX_HISTORY_MS, 365 * DAY_MS, 30 * DAY_MS, 7 * DAY_MS];
  let nextAt = Infinity;
  for (let tier = 0; tier < tierStarts.length; tier++) {
    const end = tier === 3 ? retained.length : ends[tier];
    const first = tierStarts[tier] < end ? retained[tierStarts[tier]] : undefined;
    if (first) {
      const timestamp = tier === 0 ? lastTimestamp(first) : first.timestamp;
      nextAt = Math.min(nextAt, Math.max(now + 1, timestamp + tierAges[tier] + 1));
    }
  }
  retentionState.set(retained, { ends, nextAt });
  return retained;
};

export const appendHistoryPoint = (history: MetricPoint[], point: MetricPoint[], now = Date.now()): MetricPoint[] => {
  const retained = applyRetention(history, now);
  const result = [...retained, ...point];
  const metadata = retentionState.get(retained);
  // A live append cannot change existing retention buckets. Maintenance starts
  // only when a sample next crosses a tier boundary.
  if (metadata) retentionState.set(result, {
    ends: metadata.ends,
    nextAt: Math.min(metadata.nextAt, (point[0]?.timestamp ?? Infinity) + 7 * DAY_MS + 1),
  });
  return applyRetention(result, now);
};

export const downsampleForRender = (points: MetricPoint[]) => {
  if (points.length <= MAX_RENDER_POINTS) return points;
  // Anchor buckets to the first timestamp; floor-to-epoch could create 801.
  const first = points[0].timestamp;
  const width = Math.max(1, (points[points.length - 1].timestamp - first + 1) / MAX_RENDER_POINTS);
  const result: MetricPoint[] = [];
  for (let start = 0; start < points.length;) {
    const bucket = Math.min(MAX_RENDER_POINTS - 1, Math.floor((points[start].timestamp - first) / width));
    let end = start + 1;
    while (end < points.length && Math.min(MAX_RENDER_POINTS - 1, Math.floor((points[end].timestamp - first) / width)) === bucket) end++;
    result.push(aggregateBucket(points, start, end, points[start].timestamp));
    start = end;
  }
  return result;
};

export const filterRange = (history: MetricPoint[], range: MetricsRange) => {
  if (range === "all") return history;
  const index = lowerBound(history, Date.now() - RANGE_MS[range]);
  return index === 0 ? history : history.slice(index);
};

export const summarizeUptime = (points: MetricPoint[]): UptimeSummary => {
  let count = 0, onlineCount = 0, offlineEvents = 0;
  let previousOnline = true;
  for (const point of points as HistoryPoint[]) {
    const item = summary(point);
    count += item.count; onlineCount += item.onlineCount;
    const events = point.offlineEvents ?? (item.firstOnline ? 0 : 1);
    offlineEvents += events;
    if (!previousOnline && !item.firstOnline && events > 0) offlineEvents--;
    previousOnline = item.lastOnline;
  }
  return { percent: count ? onlineCount / count * 100 : null, offlineEvents, totalPoints: count };
};

export const pointToMetrics = (point: MetricPoint): ServerMetrics => ({
  serverId: point.serverId,
  timestamp: new Date(point.timestamp).toISOString(),
  cpuPercent: point.cpuPercent, ramUsedMb: point.ramUsedMb, ramTotalMb: point.ramTotalMb,
  ramPercent: point.ramPercent, diskUsed: point.diskUsed, diskTotal: point.diskTotal,
  diskPercent: point.diskPercent, loadAverage: point.loadAverage,
  uptimeSec: point.uptimeSec, uptime: point.uptime,
  rxBytes: point.totalRxBytes, txBytes: point.totalTxBytes,
  totalRxBytes: point.totalRxBytes, totalTxBytes: point.totalTxBytes,
  totalTrafficBytes: point.totalTrafficBytes, pingMs: point.pingMs, isOnline: point.isOnline,
});
