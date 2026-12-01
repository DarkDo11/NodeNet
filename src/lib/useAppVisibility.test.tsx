import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useAppVisibility } from "./useAppVisibility";

const native = vi.hoisted(() => ({
  isVisible: vi.fn(async () => true), isMinimized: vi.fn(async () => false),
  onFocusChanged: vi.fn(async (_callback: () => void) => () => {}),
  onResized: vi.fn(async (_callback: () => void) => () => {}),
}));
const listeners = vi.hoisted(() => new Map<string, (event: { payload: boolean }) => void>());
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => native }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async (name, callback) => { listeners.set(name, callback); return () => listeners.delete(name); }) }));
beforeEach(() => { native.isVisible.mockResolvedValue(true); native.isMinimized.mockResolvedValue(false); });
afterEach(() => { cleanup(); listeners.clear(); });

it("pauses when hidden and resumes only after the native window becomes visible", async () => {
  const { result } = renderHook(useAppVisibility);
  await act(async () => {});
  expect(result.current).toBe(true);
  act(() => listeners.get("app-visibility-changed")!({ payload: false }));
  expect(result.current).toBe(false);
  native.isMinimized.mockResolvedValue(true);
  await act(async () => { listeners.get("app-visibility-changed")!({ payload: true }); });
  expect(result.current).toBe(false);
  native.isMinimized.mockResolvedValue(false);
  await act(async () => { listeners.get("app-visibility-changed")!({ payload: true }); });
  expect(result.current).toBe(true);
});
