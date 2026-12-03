import { describe, expect, test } from "bun:test";
import { statusTone, waitsOnCheck } from "./status";

describe("statusTone", () => {
  test("maps each status to its colour family", () => {
    expect(statusTone("succeeded")).toBe("ok");
    expect(statusTone("failed")).toBe("bad");
    expect(statusTone("skipped")).toBe("skip");
    expect(statusTone("running")).toBe("run");
    expect(statusTone("queued")).toBe("wait");
    expect(statusTone("cancelled")).toBe("neutral");
    expect(statusTone("expired")).toBe("neutral");
  });

  test("shows a status from a newer scheduler as neutral", () => {
    expect(statusTone("paused_forever")).toBe("neutral");
  });
});

describe("waitsOnCheck", () => {
  test("a queued run waiting on a check, readiness, a need or a backoff can be checked now", () => {
    for (const because of ["not_ready", "need_not_met", "backing_off"]) {
      expect(waitsOnCheck({ status: "queued", queued_because: because })).toBe(
        true,
      );
    }
  });
  test("other waits and finished runs cannot", () => {
    expect(
      waitsOnCheck({ status: "queued", queued_because: "no_free_worker" }),
    ).toBe(false);
    expect(waitsOnCheck({ status: "running", queued_because: null })).toBe(
      false,
    );
  });
});
