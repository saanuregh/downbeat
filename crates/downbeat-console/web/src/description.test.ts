import { describe, expect, test } from "bun:test";
import { paragraphs } from "./description";

describe("paragraphs", () => {
  test("splits on blank lines, joins lines, and marks inline code", () => {
    expect(
      paragraphs("Reads one market.\nAll day.\n\nFrom `tickerconnect` (Go)."),
    ).toEqual([
      [{ code: false, text: "Reads one market. All day." }],
      [
        { code: false, text: "From " },
        { code: true, text: "tickerconnect" },
        { code: false, text: " (Go)." },
      ],
    ]);
    expect(paragraphs("An `unclosed tick")).toEqual([
      [{ code: false, text: "An `unclosed tick" }],
    ]);
    expect(paragraphs("")).toEqual([]);
  });
});
