import { describe, expect, it } from "vitest";
import { appendCommandOutput } from "./commandOutput";

describe("retained command output", () => {
  it("bounds recent output without splitting a surrogate pair", () => {
    expect(appendCommandOutput("old output", "😀😀end", 6)).toBe("😀end");
  });
  it("keeps newlines and an unterminated final chunk exactly", () => {
    expect(appendCommandOutput("a\n", "b\nlast", 100)).toBe("a\nb\nlast");
  });
});
