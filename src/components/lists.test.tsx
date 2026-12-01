import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import Clients from "./Clients";
import EventsLog from "./EventsLog";
import type { AlertEvent, ServerConfig, ThreeXClient, ThreeXInbound } from "../types";

afterEach(cleanup);

it("keeps client DOM bounded while all filtered clients remain reachable", () => {
  const clients = Array.from({ length: 100 }, (_, i) => ({
    id: String(i), email: `client${String(i).padStart(3, "0")}`, inboundId: 1,
    inboundRemark: "test", protocol: "vless", port: 443, enable: true, status: "active",
    up: 1, down: 2, total: 0, expiryTime: 0, expiry: "Never", usedPercent: 0,
  } satisfies ThreeXClient));
  const onQr = vi.fn();
  const { container } = render(<Clients server={{ id: "s1" } as ServerConfig}
    inbound={{ id: 1, protocol: "vless", port: 443 } as ThreeXInbound} clients={clients}
    isLoading={false} isRunningAction={false} onRefresh={vi.fn()} onAddClient={vi.fn()}
    onReset={vi.fn()} onDelete={vi.fn()} onExtend={vi.fn()} onQr={onQr}
    onResetAllExpired={vi.fn()} onDeleteAllDisabled={vi.fn()} onExportCsv={vi.fn()} />);
  expect(container.querySelectorAll(".client-card").length).toBeLessThanOrEqual(24);
  fireEvent.click(screen.getByRole("button", { name: "Next clients page" }));
  expect(screen.getByText("client024")).toBeTruthy();
  fireEvent.click(screen.getAllByTitle("Show QR")[0]);
  expect(onQr).toHaveBeenCalledWith(clients[24]);
  fireEvent.change(screen.getByPlaceholderText("email"), { target: { value: "client099" } });
  expect(screen.getByText("client099")).toBeTruthy();
  expect(container.querySelectorAll(".client-card")).toHaveLength(1);
});

it("keeps events DOM bounded and reaches the oldest event", () => {
  const events = Array.from({ length: 120 }, (_, i) => ({
    id: String(i), level: "info", kind: "test", timestamp: "2026-12-01T00:00:00Z",
    message: `event-${i}`,
  } as AlertEvent));
  const { container } = render(<EventsLog events={events} error={null} onRefresh={vi.fn()} />);
  expect(container.querySelectorAll(".events-table.row").length).toBeLessThanOrEqual(50);
  fireEvent.click(screen.getByRole("button", { name: "Next events page" }));
  fireEvent.click(screen.getByRole("button", { name: "Next events page" }));
  expect(screen.getByText("event-119")).toBeTruthy();
});
