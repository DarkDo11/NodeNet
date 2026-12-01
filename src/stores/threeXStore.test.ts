import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { useThreeXStore } from "./threeXStore";
import type { ServerConfig, ThreeXInbound } from "../types";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const server = { id: "s1", panelUrl: "https://panel.test" } as ServerConfig;
const inbound: ThreeXInbound = {
  id: 0, remark: "test", protocol: "vless", port: 443, enable: true,
  up: 10, down: 20, total: 0, clientCount: 3,
};

beforeEach(() => {
  vi.mocked(invoke).mockReset();
  useThreeXStore.setState({
    inboundsByServer: {}, clientsByInbound: {}, selectedInboundIdByServer: {},
    loadingInboundsById: {}, loadingClientsById: {}, errorByServer: {},
  });
});

describe("panel refresh work", () => {
  it("shares an inbounds request with a simultaneous global refresh", async () => {
    let resolve!: (value: ThreeXInbound[]) => void;
    vi.mocked(invoke).mockImplementation((command) => command === "get_inbounds"
      ? new Promise((done) => { resolve = done as typeof resolve; })
      : Promise.resolve([]));
    const selected = useThreeXStore.getState().loadInbounds("s1");
    const global = useThreeXStore.getState().refreshGlobalStats([server]);
    expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === "get_inbounds")).toHaveLength(1);
    resolve([inbound]);
    await Promise.all([selected, global]);
    expect(useThreeXStore.getState().inboundsByServer.s1).toEqual([inbound]);
  });

  it("loads only inbounds until the clients view requests clients", async () => {
    vi.mocked(invoke).mockResolvedValue([inbound]);
    await useThreeXStore.getState().loadInbounds("s1");
    expect(vi.mocked(invoke).mock.calls.map(([name]) => name)).toEqual(["get_inbounds"]);
    expect(useThreeXStore.getState().selectedInboundIdByServer.s1).toBe(0);
  });

  it("coalesces clients requests and allows a retry after failure", async () => {
    let reject!: (reason: Error) => void;
    vi.mocked(invoke).mockImplementationOnce(() => new Promise((_, fail) => { reject = fail; }));
    const a = useThreeXStore.getState().loadClients("s1", 0);
    const b = useThreeXStore.getState().loadClients("s1", 0);
    expect(invoke).toHaveBeenCalledTimes(1);
    reject(new Error("offline"));
    await Promise.all([a, b]);
    vi.mocked(invoke).mockResolvedValue([]);
    await useThreeXStore.getState().loadClients("s1", 0);
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(useThreeXStore.getState().loadingClientsById.s1).toBe(false);
    expect(useThreeXStore.getState().errorByServer.s1).toBe("");
  });

  it("clears loading when two inbounds finish in the same turn", async () => {
    const resolvers: Array<(value: unknown[]) => void> = [];
    vi.mocked(invoke).mockImplementation(() => new Promise((done) => { resolvers.push(done); }));
    const a = useThreeXStore.getState().loadClients("s1", 0);
    const b = useThreeXStore.getState().loadClients("s1", 1);
    resolvers.forEach((resolve) => resolve([]));
    await Promise.all([a, b]);
    expect(useThreeXStore.getState().loadingClientsById.s1).toBe(false);
  });

  it("refreshes a changed server set after an older global request finishes", async () => {
    let resolve!: (value: ThreeXInbound[]) => void;
    vi.mocked(invoke).mockImplementationOnce(() => new Promise((done) => { resolve = done as typeof resolve; }));
    vi.mocked(invoke).mockResolvedValue([inbound]);
    const old = useThreeXStore.getState().refreshGlobalStats([server]);
    const changed = useThreeXStore.getState().refreshGlobalStats([{ ...server, id: "s2" }]);
    resolve([inbound]);
    await Promise.all([old, changed]);
    expect(vi.mocked(invoke).mock.calls.map(([, args]) => (args as { serverId: string }).serverId)).toEqual(["s1", "s2"]);
  });

  it("fetches fresh clients after a mutation even when an older read is pending", async () => {
    let resolve!: (value: unknown[]) => void;
    const stale = { id: "c1", email: "old", up: 100 };
    const fresh = { ...stale, up: 0 };
    let reads = 0;
    vi.mocked(invoke).mockImplementation((command) => {
      if (command === "get_clients") {
        reads++;
        return reads === 1 ? new Promise((done) => { resolve = done; }) : Promise.resolve([fresh]);
      }
      return Promise.resolve(undefined);
    });
    const old = useThreeXStore.getState().loadClients("s1", 0);
    const reset = useThreeXStore.getState().resetClientTraffic("s1", 0, "c1");
    await Promise.resolve();
    resolve([stale]);
    await Promise.all([old, reset]);
    expect(reads).toBe(2);
    expect(useThreeXStore.getState().clientsByInbound["s1:0"][0].up).toBe(0);
  });

  it("refreshes inbound counts after deletion instead of consuming an older global read", async () => {
    let resolve!: (value: ThreeXInbound[]) => void;
    let reads = 0;
    vi.mocked(invoke).mockImplementation((command) => {
      if (command === "get_inbounds") {
        reads++;
        return reads === 1 ? new Promise((done) => { resolve = done as typeof resolve; })
          : Promise.resolve([{ ...inbound, clientCount: 0 }]);
      }
      return Promise.resolve([]);
    });
    const global = useThreeXStore.getState().refreshGlobalStats([server]);
    const remove = useThreeXStore.getState().deleteClient("s1", 0, "c1");
    await Promise.resolve();
    resolve([inbound]);
    await Promise.all([global, remove]);
    expect(reads).toBe(2);
    expect(useThreeXStore.getState().inboundsByServer.s1[0].clientCount).toBe(0);
    expect(useThreeXStore.getState().clientsByInbound["s1:0"]).toEqual([]);
  });
});
