import { describe, expect, test } from "bun:test";
import {
  entryMatches,
  firstParagraph,
  jobMatches,
  nameSuggestions,
  ranInDays,
} from "./screen-filters";

const day = (counts: Partial<Record<string, number>>) => ({
  date: "2026-12-01",
  succeeded: 0,
  failed: 0,
  skipped: 0,
  cancelled: 0,
  expired: 0,
  warned: 0,
  failure_rate: null,
  median_seconds: null,
  p90_seconds: null,
  longest_seconds: null,
  ...counts,
});

describe("jobMatches", () => {
  const job = {
    name: "read_scripmaster",
    pipeline: "pre_market",
    description: "The broker's `scripmaster` into Postgres.\n\nToday: M8.",
  };

  test("matches the name, the pipeline or the description, ignoring case", () => {
    for (const needle of ["", "SCRIP", "pre_market", "postgres", "today: m8"])
      expect(jobMatches(job, needle)).toBe(true);
    expect(jobMatches(job, "bhav")).toBe(false);
    expect(jobMatches({ ...job, description: null }, "postgres")).toBe(false);
  });
});

describe("entryMatches", () => {
  test("matches the schedule or the job", () => {
    const entry = { schedule: "read_scripmaster_nse", job: "read_scripmaster" };
    expect(entryMatches(entry, "_NSE")).toBe(true);
    expect(entryMatches(entry, "scripmaster")).toBe(true);
    expect(entryMatches(entry, "  ")).toBe(true);
    expect(entryMatches(entry, "bhav")).toBe(false);
  });
});

describe("ranInDays", () => {
  test("is true when any day counts a run of any ending", () => {
    expect(ranInDays({ days: [day({}), day({})] })).toBe(false);
    expect(ranInDays({ days: [day({}), day({ expired: 1 })] })).toBe(true);
    expect(ranInDays({ days: [day({ skipped: 2 })] })).toBe(true);
  });
});

describe("nameSuggestions", () => {
  test("lists each job, pipeline and queue once, sorted", () => {
    expect(
      nameSuggestions([
        { name: "b", pipeline: "p2", queue: "default" },
        { name: "a", pipeline: "p1", queue: "heavy" },
        { name: "c", pipeline: "p1", queue: "default" },
      ]),
    ).toEqual({
      jobs: ["a", "b", "c"],
      pipelines: ["p1", "p2"],
      queues: ["default", "heavy"],
    });
  });
});

describe("firstParagraph", () => {
  test("is the text before the first blank line", () => {
    expect(firstParagraph("One.\nTwo.\n\nThree.")).toBe("One.\nTwo.");
    expect(firstParagraph("Only.")).toBe("Only.");
  });
});
