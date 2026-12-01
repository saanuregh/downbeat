import { describe, expect, test } from "bun:test";
import { knownDescription, rememberDescriptions } from "./job-descriptions";

describe("job descriptions", () => {
  test("are remembered per scheduler and job, a job without one as null", () => {
    expect(knownDescription("prod", "echo")).toBeUndefined();
    rememberDescriptions("prod", [
      { name: "echo", description: "Says it back." },
      { name: "quiet", description: null },
    ]);
    expect(knownDescription("prod", "echo")).toBe("Says it back.");
    expect(knownDescription("prod", "quiet")).toBeNull();
    expect(knownDescription("staging", "echo")).toBeUndefined();
  });
});
