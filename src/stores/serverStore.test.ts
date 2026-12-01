import { beforeEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { useServerStore } from "./serverStore";
import type { PingResult, ServerConfig } from "../types";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

beforeEach(() => {
  vi.mocked(invoke).mockReset();
  useServerStore.setState({
    servers: ["a", "b", "c"].map((id) => ({ id }) as ServerConfig),
    statusById: {}, _pingAllInFlight: false,
  });
});

it("publishes all server statuses in a single batch", async () => {
  vi.mocked(invoke).mockImplementation(async (_, args) => ({
    serverId: (args as { serverId: string }).serverId, status: "online",
    latencyMs: 10, message: "ok", checkedAt: "2026-12-01T00:00:00Z",
  } satisfies PingResult));
  const observed: number[] = [];
  const unsubscribe = useServerStore.subscribe((state, previous) => {
    if (state.statusById !== previous.statusById) observed.push(Object.keys(state.statusById).length);
  });
  await useServerStore.getState().pingAllServers();
  unsubscribe();
  expect(observed).toEqual([3]);
});
