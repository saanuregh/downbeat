import { describe, expect, test } from "bun:test";
import { withQueryParam } from "./router";

describe("withQueryParam", () => {
  test("sets, replaces and removes one parameter, keeping the others", () => {
    expect(withQueryParam("/s/a/calendar", "find", "nse")).toBe(
      "/s/a/calendar?find=nse",
    );
    expect(
      withQueryParam("/s/a/calendar?date=2026-12-01&find=nse", "find", "bse"),
    ).toBe("/s/a/calendar?date=2026-12-01&find=bse");
    expect(
      withQueryParam("/s/a/calendar?date=2026-12-01&find=nse", "find", ""),
    ).toBe("/s/a/calendar?date=2026-12-01");
    expect(withQueryParam("/s/a/jobs?find=x", "find", null)).toBe("/s/a/jobs");
  });

  test("encodes the value", () => {
    expect(withQueryParam("/s/a/jobs", "find", "a b&c")).toBe(
      "/s/a/jobs?find=a+b%26c",
    );
  });
});
