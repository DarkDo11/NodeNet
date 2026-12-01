import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useServerStore } from "./stores/serverStore";
import { useMetricsStore } from "./stores/metricsStore";
import { useThreeXStore } from "./stores/threeXStore";
import { useEventsStore } from "./stores/eventsStore";
import type { ServerConfig } from "./types";
import App from "./App";

const { chartRender } = vi.hoisted(() => ({ chartRender: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ setTitle: vi.fn(async () => {}), startDragging: vi.fn(async () => {}), isVisible: vi.fn(async () => true), isMinimized: vi.fn(async () => false), onFocusChanged: vi.fn(async () => () => {}), onResized: vi.fn(async () => () => {}) }) }));
vi.mock("./components/Dashboard", () => ({ default: (props: unknown) => { chartRender(props); return <div>dashboard</div>; } }));
vi.mock("./components/Sidebar", () => ({ default: ({ onChangeView }: { onChangeView: (view: string) => void }) => <button onClick={() => onChangeView("settings")}>Settings tab</button> }));
vi.mock("./components/Topbar", () => ({ default: () => null }));
vi.mock("./components/Settings", () => ({ default: () => <div>settings</div> }));
vi.mock("./components/TerminalView", () => ({ default: () => null }));
vi.mock("./components/CommandOutputModal", () => ({ default: () => null }));
vi.mock("./components/UpdateChecker", () => ({ default: () => null }));
vi.mock("./components/SslCertificates", () => ({ default: () => null }));

const idle = async () => {};
beforeEach(() => {
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener: vi.fn(), removeEventListener: vi.fn() }));
  const server = { id: "a", name: "A", host: "test", sshPort: 22, sshUser: "root", country: "US", sslVerify: true } satisfies ServerConfig;
  useServerStore.setState({ servers: [server], selectedServerId: "a", isLoading: false, loadServers: idle, pingAllServers: idle, monitorServerId: null, monitorBastionId: null });
  useMetricsStore.setState({ metricsByServer: {}, historyByServer: {}, pollingServers: new Set(), errorByServer: {}, loadMetricsCache: idle, fetchMetrics: idle });
  useThreeXStore.setState({ refreshGlobalStats: idle });
  useEventsStore.setState({ events: [], toasts: [], loadEvents: idle, attachAlertListeners: async () => () => {} });
});
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it("does not redraw the selected dashboard when another server starts polling", async () => {
  render(<App />);
  await act(async () => {});
  chartRender.mockClear();
  act(() => useMetricsStore.setState({ pollingServers: new Set(["b"]) }));
  expect(chartRender).not.toHaveBeenCalled();
});

it("does not prepare chart history on the settings tab", async () => {
  const prepare = vi.fn(() => []);
  useMetricsStore.setState({ getMetricsForRange: prepare });
  render(<App />);
  await act(async () => {});
  fireEvent.click(screen.getByRole("button", { name: "Settings tab" }));
  prepare.mockClear();
  act(() => useMetricsStore.setState({ historyByServer: { b: [] } }));
  expect(prepare).not.toHaveBeenCalled();
});
