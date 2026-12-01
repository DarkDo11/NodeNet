import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { useSerialPoll } from "./useSerialPoll";

afterEach(() => { cleanup(); vi.useRealTimers(); });

it("waits for the current poll and stops scheduling after becoming hidden", async () => {
  vi.useFakeTimers();
  let finish!: () => void;
  const task = vi.fn(() => new Promise<void>((resolve) => { finish = resolve; }));
  const { rerender } = renderHook(({ visible }) => useSerialPoll(task, 1000, visible), { initialProps: { visible: true } });
  expect(task).toHaveBeenCalledTimes(1);
  await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
  expect(task).toHaveBeenCalledTimes(1);
  await act(async () => { finish(); });
  await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
  expect(task).toHaveBeenCalledTimes(2);
  rerender({ visible: false });
  await act(async () => { finish(); await vi.advanceTimersByTimeAsync(5000); });
  expect(task).toHaveBeenCalledTimes(2);
  rerender({ visible: true });
  expect(task).toHaveBeenCalledTimes(3);
});
