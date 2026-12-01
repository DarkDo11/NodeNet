import { beforeEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { useEventsStore } from "./eventsStore";
import type { AlertEvent } from "../types";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

const event = (id: string) => ({ id, level: "info", kind: "test", message: id, timestamp: "2026-12-01T00:00:00Z" } as AlertEvent);
beforeEach(() => { vi.mocked(invoke).mockReset(); useEventsStore.setState({ events: [], toasts: [], error: null }); });

it("preserves an alert received while an older snapshot is loading", async () => {
  let resolve!: (events: AlertEvent[]) => void;
  vi.mocked(invoke).mockImplementation(() => new Promise((done) => { resolve = done as typeof resolve; }));
  useEventsStore.setState({ events: [event("old")] });
  const pending = useEventsStore.getState().loadEvents();
  useEventsStore.setState({ events: [event("new"), event("old")] });
  resolve([event("old")]);
  await pending;
  expect(useEventsStore.getState().events.map(({ id }) => id)).toEqual(["new", "old"]);
});

it("keeps event and toast references for an unchanged snapshot", async () => {
  const events = [event("old")];
  useEventsStore.setState({ events });
  const toasts = useEventsStore.getState().toasts;
  vi.mocked(invoke).mockResolvedValue([event("old")]);
  await useEventsStore.getState().loadEvents();
  expect(useEventsStore.getState().events).toBe(events);
  expect(useEventsStore.getState().toasts).toBe(toasts);
});
