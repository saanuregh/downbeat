import { describe, expect, test } from "bun:test";
import { callCommand, parseTimeout } from "./start-request";

describe("parseTimeout", () => {
  test("reads seconds, units and their sums", () => {
    expect(parseTimeout("")).toBeNull();
    expect(parseTimeout("  ")).toBeNull();
    expect(parseTimeout("0")).toBe(0);
    expect(parseTimeout("90")).toBe(90);
    expect(parseTimeout("90s")).toBe(90);
    expect(parseTimeout("10m")).toBe(600);
    expect(parseTimeout("1h30m")).toBe(5400);
    expect(parseTimeout("1h 30m 5s")).toBe(5405);
    expect(parseTimeout("2H")).toBe(7200);
  });

  test("refuses anything else", () => {
    for (const text of ["abc", "1.5m", "-1", "10x", "m", "1m1m", "10 m s"])
      expect(parseTimeout(text)).toBe("invalid");
  });
});

describe("callCommand", () => {
  const path = "/v1/jobs/reads_a_market/runs";

  test("pipes the body to downbeat call", () => {
    expect(
      callCommand({ path, body: { input: { market: "bse" } }, local: false }),
    ).toBe(
      `printf '%s\\n' '{"input":{"market":"bse"}}' | downbeat call --body - POST '${path}'`,
    );
  });

  test("uses --local, asks for administer when the body needs it, and quotes quotes", () => {
    expect(
      callCommand({
        path,
        body: { input: "it's", ignore_conditions: true },
        local: true,
      }),
    ).toBe(
      `printf '%s\\n' '{"input":"it'\\''s","ignore_conditions":true}' | downbeat call --local --scope administer --body - POST '${path}'`,
    );
    expect(
      callCommand({ path, body: { timeout_seconds: 60 }, local: true }),
    ).toContain("--scope administer");
    expect(
      callCommand({
        path: "/v1/schedules/it's%20(x)/runs",
        body: {},
        local: true,
      }),
    ).toEndWith(`POST '/v1/schedules/it'\\''s%20(x)/runs'`);
    expect(
      callCommand({ path, body: { timeout_seconds: null }, local: true }),
    ).not.toContain("--scope");
  });
});
