import { describe, expect, it } from "vitest";
import { aggregatePoints, appendHistoryPoint, applyRetention, mergeHistories, normalizeHistory, summarizeUptime } from "./metricsHistory";
import type { MetricPoint } from "../types";
const day = 86400000;
const now = Date.UTC(2026, 11, 1, 12);
const points = (timestamps: number[], extra: Record<string, unknown>[] = []): MetricPoint[] => normalizeHistory("s",
  timestamps.map((timestamp, i) => ({ serverId: "s", timestamp, cpu: 10, ram: 20, disk: 30,
    totalRxBytes: i * 100, totalTxBytes: i * 200, isOnline: true, pingMs: 10, ...extra[i] })));

describe("history compaction", () => {
  it("preserves weighted averages, offline transitions and counter resets across repeated compaction and restart", () => {
    const source = points([now, now + 1000, now + 2000, now + 60000], [
      { isOnline: false }, { isOnline: false }, { cpu: 30, totalRxBytes: 400 }, { cpu: 90, totalRxBytes: 50 },
    ]);
    const minutes = aggregatePoints(source, 60000);
    const restarted = normalizeHistory("s", JSON.parse(JSON.stringify(minutes)));
    const hours = aggregatePoints(restarted, 3600000);
    expect(hours).toHaveLength(1);
    expect(hours[0].cpu).toBe(60);
    expect(hours[0].totalRxBytes).toBe(50);
    expect(hours[0].offlineEvents).toBe(1);
    expect(summarizeUptime(hours)).toEqual({ percent: 50, offlineEvents: 1, totalPoints: 4 });
  });

  it("retains old bucket objects through appends and newly loaded deltas", () => {
    const source = points([now - 8 * day, now - 8 * day + 1000, now - 10000]);
    const retained = applyRetention(source, now);
    const oldBucket = retained[0];
    const live = appendHistoryPoint(retained, points([now]), now);
    const synced = applyRetention(mergeHistories(live, points([now + 10000])), now + 10000);
    expect(synced[0]).toBe(oldBucket);
    expect(synced).toHaveLength(4);
  });

  it("moves only an expiring raw bucket into the existing five minute aggregate", () => {
    const retentionNow = now + 60000;
    const bucket = retentionNow - 7 * day - 60000;
    const retained = applyRetention(points([bucket, bucket + 1000, retentionNow - 7 * day + 1000], [
      { cpu: 10 }, { cpu: 30 }, { cpu: 80 },
    ]), retentionNow);
    const advanced = applyRetention(retained, retentionNow + 2000);
    expect(advanced).toHaveLength(1);
    expect(advanced[0].cpu).toBe(40);
    expect(summarizeUptime(advanced)).toEqual({ percent: 100, offlineEvents: 0, totalPoints: 3 });
  });

  it("keeps a daily aggregate through its last sample's two-year boundary, including after restart", () => {
    const sampleAt = now - 730 * day + 3600000;
    const retained = applyRetention(points([sampleAt]), now);
    expect(retained[0].timestamp).toBeLessThan(now - 730 * day);
    expect(applyRetention(retained, now + 1000)).toBe(retained);
    const restarted = normalizeHistory("s", JSON.parse(JSON.stringify(retained)));
    const restored = applyRetention(restarted, now + 1000);
    expect(restored).toHaveLength(1);
    expect(summarizeUptime(restored).totalPoints).toBe(1);
    expect(applyRetention(restored, sampleAt + 730 * day)).toHaveLength(1);
    expect(applyRetention(restored, sampleAt + 730 * day + 1)).toEqual([]);
  });

  it("combines colliding daily and hourly bucket timestamps without losing original samples", () => {
    const dayStart = now - 12 * 3600000 - 365 * day;
    const retentionNow = dayStart + 365 * day + 30 * 60000;
    const retained = applyRetention(points([dayStart + 5 * 60000, dayStart + 35 * 60000], [
      { cpu: 20 }, { cpu: 80 },
    ]), retentionNow);
    expect(retained).toHaveLength(1);
    expect(retained[0].cpu).toBe(50);
    expect(summarizeUptime(retained).totalPoints).toBe(2);
    expect(applyRetention(retained, retentionNow + 10000)).toBe(retained);
  });

  it("does not hide a newer raw point after a recent legacy offline summary", () => {
    const legacy = points([now], [{ isOnline: false, offlineEvents: 1 }]);
    const merged = mergeHistories(legacy, points([now + 1000]));
    expect(merged).toHaveLength(2);
    expect(merged[1].timestamp).toBe(now + 1000);
  });

  it("replaces a partial aggregate with a newer canonical checkpoint without losing offline or counter metadata", () => {
    const bucket = now - 8 * day;
    const source = points([bucket + 60000, bucket + 120000], [
      { cpu: 20, totalRxBytes: 100, isOnline: true },
      { cpu: 0, totalRxBytes: 250, isOnline: false },
    ]);
    const partial = aggregatePoints(source.slice(0, 1), 300000);
    const canonical = aggregatePoints(source, 300000);
    const merged = applyRetention(mergeHistories(partial, canonical), now);
    expect(merged).toHaveLength(1);
    expect(summarizeUptime(merged)).toEqual({ percent: 50, offlineEvents: 1, totalPoints: 2 });
    expect(merged[0].totalRxBytes).toBe(250);
    expect(merged[0]).toEqual(canonical[0]);
    expect(mergeHistories(merged, partial)).toBe(merged);
    expect(mergeHistories(merged, canonical)).toBe(merged);
  });

  it("replaces raw samples covered by an incoming checkpoint while retaining newer live raw samples", () => {
    const bucket = now - 8 * day;
    const raw = points([bucket + 60000, bucket + 120000, bucket + 180000], [
      { cpu: 20, totalRxBytes: 100 }, { cpu: 40, totalRxBytes: 300 },
      { cpu: 60, totalRxBytes: 600 },
    ]);
    const canonical = aggregatePoints(raw.slice(0, 2), 300000);
    const union = mergeHistories([raw[0], raw[2]], canonical);
    expect(union).toHaveLength(2);
    expect(union[0]).toEqual(canonical[0]);
    expect(union[1].timestamp).toBe(bucket + 180000);
    expect(union[1].totalRxBytes).toBe(600);
    expect(union[1].rxRateBps).toBe(5);
    expect(summarizeUptime(union).totalPoints).toBe(3);
    const retained = applyRetention(union, now);
    expect(retained[0].cpu).toBe(40);
    expect(retained[0].totalRxBytes).toBe(600);
    expect(summarizeUptime(retained).totalPoints).toBe(3);
  });

  it("does not count backfilled raw samples already covered by an aggregate twice", () => {
    const bucket = now - 8 * day;
    const retained = applyRetention(points([bucket, bucket + 1000, bucket + 2000], [
      { cpu: 10 }, { cpu: 20 }, { cpu: 30 },
    ]), now);
    const backfill = points([bucket + 1000, bucket + 2000, bucket + 3000], [
      { cpu: 20 }, { cpu: 30 }, { cpu: 100, totalRxBytes: 900 },
    ]);
    const merged = applyRetention(mergeHistories(retained, backfill), now);
    expect(merged).toHaveLength(1);
    expect(merged[0].cpu).toBe(40);
    expect(merged[0].totalRxBytes).toBe(900);
    expect(summarizeUptime(merged).totalPoints).toBe(4);
  });

  it.each([
    { states: [true, true], offsets: [0, 5000], want: 40 },
    { states: [true, true, false], offsets: [0, 1000, 2000], want: 0 },
  ])("calculates the next raw rate from the aggregate's actual last sample ($want B/s)", ({ states, offsets, want }) => {
    const source = points(offsets.map((offset) => now + offset), states.map((isOnline, i) => ({
      isOnline, totalRxBytes: i === states.length - 1 ? 300 : 100,
    })));
    const compacted = aggregatePoints(source, 60000);
    const next = points([now + 10000], [{ totalRxBytes: 500 }]);
    const merged = mergeHistories(compacted, next);
    expect(merged[1].rxRateBps).toBe(want);
  });

  it("counts a continuous offline period once across compacted and raw boundaries", () => {
    const source = points([now - 60000, now - 59000, now + 1000], [
      { isOnline: false }, { isOnline: false }, { isOnline: false },
    ]);
    const compacted = aggregatePoints(source.slice(0, 2), 60000);
    expect(summarizeUptime([...compacted, source[2]])).toEqual({ percent: 0, offlineEvents: 1, totalPoints: 3 });
  });
});
