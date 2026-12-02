import { describe, expect, test } from "bun:test";
import {
  dateTone,
  dayLabel,
  defaultDate,
  formatDay,
  validDatesIn,
  wantsBackfill,
} from "./dates";

const recent = [
  { date: "2026-11-16", state: "succeeded" },
  { date: "2026-11-17", state: "off" },
  { date: "2026-11-18", state: "missing" },
  { date: "2026-11-19", state: "failed" },
  { date: "2026-11-20", state: "off" },
];

describe("date states", () => {
  test("each state has a tone, and an unknown word is neutral", () => {
    expect(dateTone("succeeded")).toBe("ok");
    expect(dateTone("failed")).toBe("bad");
    expect(dateTone("missing")).toBe("bad");
    expect(dateTone("skipped")).toBe("skip");
    expect(dateTone("running")).toBe("run");
    expect(dateTone("queued")).toBe("wait");
    expect(dateTone("off")).toBe("neutral");
    expect(dateTone("something_new")).toBe("neutral");
  });

  test("only missing and failed dates want a backfill", () => {
    expect(wantsBackfill("missing")).toBe(true);
    expect(wantsBackfill("failed")).toBe(true);
    for (const state of ["succeeded", "skipped", "off", "running", "queued"])
      expect(wantsBackfill(state)).toBe(false);
  });

  test("labels name the weekday and date", () => {
    expect(formatDay("2026-11-18")).toBe("Wed 18 Nov");
    expect(formatDay("not a date")).toBe("not a date");
    expect(dayLabel({ date: "2026-11-18", state: "missing" }, false)).toBe(
      "Wed 18 Nov: missing",
    );
    expect(dayLabel({ date: "2026-11-18", state: "missing" }, true)).toBe(
      "Wed 18 Nov: missing, backfill it",
    );
  });
});

describe("defaultDate", () => {
  test("is the latest date that is not off", () => {
    expect(defaultDate(recent)).toBe("2026-11-19");
    expect(defaultDate([])).toBeNull();
    expect(defaultDate([{ date: "2026-11-20", state: "off" }])).toBeNull();
  });
});

describe("validDatesIn", () => {
  test("counts the dates that are not off", () => {
    expect(validDatesIn(recent, "2026-11-16", "2026-11-20")).toBe(3);
    expect(validDatesIn(recent, "2026-11-18", "2026-11-18")).toBe(1);
    expect(validDatesIn(recent, "2026-11-17", "2026-11-17")).toBe(0);
  });

  test("is unknown outside the recent dates or for a bad range", () => {
    expect(validDatesIn(recent, "2026-11-15", "2026-11-18")).toBeNull();
    expect(validDatesIn(recent, "2026-11-18", "2026-11-21")).toBeNull();
    expect(validDatesIn(recent, "2026-11-19", "2026-11-18")).toBeNull();
    expect(validDatesIn(recent, "", "2026-11-18")).toBeNull();
    expect(validDatesIn([], "2026-11-18", "2026-11-18")).toBeNull();
  });
});
