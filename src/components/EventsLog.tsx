import { memo, useState } from "react";
import Pagination from "./Pagination";
import { formatDateTime } from "../lib/dateFormatters";
import { RefreshCw } from "lucide-react";
import type { AlertEvent } from "../types";

interface EventsLogProps {
  events: AlertEvent[];
  error: string | null;
  onRefresh: () => void;
}

const PAGE_SIZE = 50;

function EventsLog({ events, error, onRefresh }: EventsLogProps) {
  const [page, setPage] = useState(0);
  const currentPage = Math.min(page, Math.max(0, Math.ceil(events.length / PAGE_SIZE) - 1));
  const visibleEvents = events.slice(currentPage * PAGE_SIZE, (currentPage + 1) * PAGE_SIZE);
  return (
    <main className="content">
      <header className="dashboard-header">
        <div>
          <p className="eyebrow">Alerts</p>
          <h2>Events Log</h2>
          <span className="server-target">{events.length} events in memory</span>
        </div>
        <button className="command-button" onClick={onRefresh}>
          <RefreshCw size={16} />
          <span>Refresh</span>
        </button>
      </header>

      {error ? (
        <div className="error-state">
          <div>
            <strong>Events unavailable</strong>
            <span>{error}</span>
          </div>
          <button className="command-button" onClick={onRefresh}>Retry</button>
        </div>
      ) : null}

      <Pagination page={currentPage} pageSize={PAGE_SIZE} total={events.length} label="events" onPage={setPage} />
      <section className="events-panel">
        <div className="events-table header">
          <span>Type</span>
          <span>Server</span>
          <span>Time</span>
          <span>Message</span>
        </div>
        {visibleEvents.map((event) => (
          <div key={event.id} className="events-table row">
            <span className={`status-label ${event.level}`}>{event.level}</span>
            <span>{event.serverName ?? event.serverId ?? "--"}</span>
            <code>{formatDateTime(event.timestamp)}</code>
            <span>{event.message}</span>
          </div>
        ))}
        {events.length === 0 ? (
          <div className="empty-state table-empty">
            <span>No events yet</span>
          </div>
        ) : null}
      </section>
    </main>
  );
}

export default memo(EventsLog);
