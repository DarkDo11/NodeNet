import { memo, useCallback, useMemo } from "react";
import { useShallow } from "zustand/react/shallow";
import { useMetricsStore } from "../stores/metricsStore";
import { useServerStore } from "../stores/serverStore";
import type { MetricPoint, ServerConfig } from "../types";
import Dashboard from "./Dashboard";

const EMPTY_HISTORY: MetricPoint[] = [];

function DashboardView({ server }: { server: ServerConfig | null }) {
  const serverId = server?.id ?? "";
  const { metrics, history, range, error, isPolling, getRange, getUptime, changeRange, fetch } =
    useMetricsStore(useShallow((state) => ({
      metrics: state.metricsByServer[serverId],
      history: state.historyByServer[serverId] ?? EMPTY_HISTORY,
      range: state.selectedRange,
      error: state.errorByServer[serverId],
      isPolling: state.pollingServers.has(serverId),
      getRange: state.getMetricsForRange,
      getUptime: state.getUptimeForRange,
      changeRange: state.setSelectedRange,
      fetch: state.fetchMetrics,
    })));
  const status = useServerStore((state) => state.statusById[serverId]);
  const points = useMemo(() => serverId ? getRange(serverId, range) : EMPTY_HISTORY,
    [getRange, history, range, serverId]);
  const uptime = useMemo(() => serverId ? getUptime(serverId, range)
    : { percent: null, offlineEvents: 0, totalPoints: 0 }, [getUptime, history, range, serverId]);
  const retry = useCallback(() => { if (serverId) void fetch(serverId); }, [fetch, serverId]);
  return <Dashboard server={server} metrics={metrics} history={points} selectedRange={range}
    uptimeSummary={uptime} status={status} error={error} isPolling={isPolling}
    onRangeChange={changeRange} onRetry={retry} />;
}

export default memo(DashboardView);
