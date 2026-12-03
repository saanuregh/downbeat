import { describe, expect, test } from "bun:test";
import {
  formatActor,
  formatStartedBy,
  reasonsCoverage,
  shortId,
  timingAgainstExpected,
  pauseRows,
} from "./format";

describe("timingAgainstExpected", () => {
  test("compares with the expectation", () => {
    expect(timingAgainstExpected(600, 600, false)).toBe(
      "10 min, about the expected 10 min",
    );
    expect(timingAgainstExpected(1800, 600, true)).toBe(
      "30 min, 3.0 times the expected 10 min; slow",
    );
    expect(timingAgainstExpected(60, 600, false)).toBe(
      "1 min, shorter than the expected 10 min",
    );
    expect(timingAgainstExpected(60, null, false)).toBe(
      "1 min; no expected duration yet",
    );
    expect(timingAgainstExpected(null, 600, false)).toBe("Not started");
  });
});

describe("shortId", () => {
  test("uses the random end of a time-ordered id, so runs made together differ", () => {
    expect(shortId("01a1f9f1-b7bd-76cf-ba10-b77b5eb72c8f")).toBe("5eb72c8f");
    expect(shortId("01a1f9f1-bbbe-706d-a1bd-7538b4668488")).toBe("b4668488");
  });
});

describe("who started a run", () => {
  test("an actor acting through a caller reads as plain words", () => {
    expect(formatActor("asha@example.com (via console)")).toBe(
      "asha@example.com via console",
    );
    expect(formatActor("billing")).toBe("billing");
  });
  test("a schedule names itself; otherwise the actor, else how it started", () => {
    expect(
      formatStartedBy({ started_by: "schedule", schedule: "market_open" }),
    ).toBe("schedule market_open");
    expect(formatStartedBy({ started_by: "person", actor: "a (via c)" })).toBe(
      "a via c",
    );
    expect(formatStartedBy({ started_by: "link" })).toBe("link");
  });
  test("a schedule run now names who asked, then the schedule", () => {
    expect(
      formatStartedBy({
        started_by: "person",
        actor: "asha (via console)",
        schedule: "read_scripmaster_upstox",
      }),
    ).toBe("asha via console, from schedule read_scripmaster_upstox");
    expect(
      formatStartedBy({
        started_by: "backfill",
        actor: "asha",
        schedule: "daily_report",
      }),
    ).toBe("schedule daily_report");
  });
});

describe("reasonsCoverage", () => {
  test("says nothing when every queued run has a reason", () => {
    expect(reasonsCoverage(3, [2, 1])).toBeNull();
    expect(reasonsCoverage(0, [])).toBeNull();
  });
  test("says how many have reasons when the server gave fewer", () => {
    expect(reasonsCoverage(600, [450, 50])).toBe(
      "Reasons for the 500 that have waited longest, of 600 queued.",
    );
  });
  test("over several queues, says the longest waits are each queue's", () => {
    expect(reasonsCoverage(610, [510], "several")).toBe(
      "Reasons for 510 of 610 queued runs: those that have waited longest in each queue.",
    );
  });
});

describe("pauseRows", () => {
  const pause = {
    paused_by: "ops",
    note: "n",
    until: null,
    paused_at: "2026-12-03T00:00:00Z",
  };
  test("the pause of everything is first and labelled Everything", () => {
    const rows = pauseRows(
      [
        { kind: "job", name: "report", pause },
        { kind: "all", name: "all", pause },
        { kind: "queue", name: "default", pause },
        { kind: "schedule", name: "nightly", pause },
      ],
      new Map([["nightly", "report"]]),
    );
    expect(rows.map((row) => [row.label, row.name, row.link])).toEqual([
      ["Everything", null, null],
      ["Job", "report", { job: "report" }],
      ["Queue", "default", "queues"],
      ["Schedule", "nightly", { job: "report" }],
    ]);
  });
  test("a schedule whose job is unknown has no link", () => {
    const rows = pauseRows(
      [{ kind: "schedule", name: "gone", pause }],
      new Map(),
    );
    expect(rows[0]?.link).toBeNull();
  });
});
