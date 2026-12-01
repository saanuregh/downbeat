import { describe, expect, test } from "bun:test";
import {
  asShape,
  fieldFor,
  formFields,
  inputFromJsonText,
  inputFromValues,
  typeWords,
  valuesFromInput,
} from "./shape-form";

const shape = {
  type_name: "CandleInput",
  fields: [
    { name: "day", type_name: "NaiveDate", compared: true },
    { name: "exchange", type_name: "String", compared: true },
    { name: "limit", type_name: "Option<u32>", compared: true },
    { name: "force", type_name: "bool", compared: false },
    { name: "symbols", type_name: "Vec<String>", compared: true },
    {
      name: "since",
      type_name: "chrono::DateTime<chrono::Utc>",
      compared: true,
    },
    { name: "ratio", type_name: "f64", compared: true },
  ],
};

describe("fieldFor", () => {
  test("chooses an editor from the Rust type", () => {
    const kinds = formFields(asShape(shape)).map((field) => [
      field.name,
      field.kind,
      field.optional,
    ]);
    expect(kinds).toEqual([
      ["day", "date", false],
      ["exchange", "text", false],
      ["limit", "integer", true],
      ["force", "boolean", false],
      ["symbols", "json", false],
      ["since", "datetime", false],
      ["ratio", "number", false],
    ]);
  });

  test("handles paths and spaces in type names", () => {
    expect(
      fieldFor({
        name: "d",
        type_name: "Option < chrono::NaiveDate >",
        compared: true,
      }),
    ).toMatchObject({
      kind: "date",
      optional: true,
    });
  });
});

describe("asShape", () => {
  test("accepts a shape without fields and rejects anything else", () => {
    expect(asShape({ type_name: "()" })).toEqual({
      type_name: "()",
      fields: [],
    });
    expect(asShape(null)).toBeNull();
    expect(asShape({ fields: [] })).toBeNull();
    expect(formFields(asShape({ type_name: "serde_json::Value" }))).toEqual([]);
  });
});

describe("a form from a shape", () => {
  const fields = formFields(asShape(shape));
  const lastInput = {
    day: "2026-11-08",
    exchange: "XNYS",
    limit: null,
    force: true,
    symbols: ["INFY", "TCS"],
    since: "2026-11-01T00:00:00Z",
    ratio: 0.5,
  };

  test("is prefilled from an earlier input and gives the same input back", () => {
    const values = valuesFromInput(fields, lastInput);
    expect(values).toEqual({
      day: "2026-11-08",
      exchange: "XNYS",
      limit: "",
      force: "true",
      symbols: '["INFY","TCS"]',
      since: "2026-11-01T00:00:00Z",
      ratio: "0.5",
    });
    expect(inputFromValues(fields, values)).toEqual({
      ok: true,
      input: { ...lastInput, since: "2026-11-01T00:00:00.000Z" },
    });
  });

  test("starts empty without an earlier input", () => {
    expect(valuesFromInput(fields, null).force).toBe("false");
    expect(valuesFromInput(fields, null).day).toBe("");
  });

  test("names each field that cannot be read", () => {
    const values = {
      ...valuesFromInput(fields, lastInput),
      day: "8 Nov",
      limit: "1.5",
      symbols: "[",
      ratio: "",
    };
    const built = inputFromValues(fields, values);
    expect(built.ok).toBe(false);
    if (!built.ok)
      expect(Object.keys(built.errors).toSorted()).toEqual([
        "day",
        "limit",
        "ratio",
        "symbols",
      ]);
  });
});

describe("the JSON box", () => {
  test("parses JSON and treats an empty box as null", () => {
    expect(inputFromJsonText('{"a":1}')).toEqual({ ok: true, input: { a: 1 } });
    expect(inputFromJsonText("  ")).toEqual({ ok: true, input: null });
    expect(inputFromJsonText("{").ok).toBe(false);
  });
});

describe("a field with values, a time and a description", () => {
  const picked = formFields(
    asShape({
      type_name: "MarketDay",
      fields: [
        {
          name: "market",
          type_name: "Market",
          compared: true,
          values: ["nse", "bse"],
          description: "The market whose files to read.",
        },
        {
          name: "compare_with",
          type_name: "Option<Market>",
          compared: true,
          values: ["nse", "bse"],
        },
        { name: "at", type_name: "chrono::NaiveTime", compared: true },
      ],
    }),
  );

  test("is a choice, or a time, with its description", () => {
    expect(
      picked.map((field) => [field.name, field.kind, field.optional]),
    ).toEqual([
      ["market", "choice", false],
      ["compare_with", "choice", true],
      ["at", "time", false],
    ]);
    expect(picked[0]?.values).toEqual(["nse", "bse"]);
    expect(picked[0]?.description).toBe("The market whose files to read.");
    expect(picked[2]?.description).toBeUndefined();
  });

  test("sends the picked value, null for none, and a time with seconds", () => {
    expect(
      inputFromValues(picked, { market: "bse", compare_with: "", at: "08:15" }),
    ).toEqual({
      ok: true,
      input: { market: "bse", compare_with: null, at: "08:15:00" },
    });
    expect(
      valuesFromInput(picked, {
        market: "nse",
        compare_with: null,
        at: "08:15:30",
      }),
    ).toEqual({ market: "nse", compare_with: "", at: "08:15:30" });
  });

  test("asks for a choice and for a time it can read", () => {
    const built = inputFromValues(picked, {
      market: "",
      compare_with: "",
      at: "8 o'clock",
    });
    expect(built).toEqual({
      ok: false,
      errors: { market: "Choose one.", at: "A time as HH:MM." },
    });
  });
});

const words = (type_name: string, values?: string[]) =>
  typeWords(fieldFor({ name: "x", type_name, compared: true, values }));

describe("typeWords", () => {
  test("says each type in plain words", () => {
    expect(words("bool")).toBe("yes or no");
    expect(words("u32")).toBe("whole number, 0 or more");
    expect(words("i64")).toBe("whole number");
    expect(words("f64")).toBe("number");
    expect(words("String")).toBe("text");
    expect(words("chrono::NaiveDate")).toBe("date");
    expect(words("NaiveTime")).toBe("time");
    expect(words("DateTime<Utc>")).toBe("date and time");
    expect(words("uuid::Uuid")).toBe("ID");
    expect(words("Market", ["nse", "bse"])).toBe("one of 2");
    expect(words("Option<NaiveDate>")).toBe("date, optional");
    expect(words("Vec<String>")).toBe("JSON list");
    expect(words("Lopsided")).toBe("JSON");
  });
});

describe("a list of values", () => {
  const listed = formFields(
    asShape({
      type_name: "Fetch",
      fields: [
        {
          name: "segments",
          type_name: "Vec<Segment>",
          compared: true,
          values: ["Equity", "Currency"],
          list: true,
        },
        {
          name: "also",
          type_name: "Option<Vec<Segment>>",
          compared: true,
          values: ["Equity", "Currency"],
          list: true,
        },
      ],
    }),
  );

  test("is checkboxes, any of its values", () => {
    expect(listed.map((field) => [field.kind, field.optional])).toEqual([
      ["choices", false],
      ["choices", true],
    ]);
    expect(listed[0] && typeWords(listed[0])).toBe("any of 2");
    expect(listed[1] && typeWords(listed[1])).toBe("any of 2, optional");
  });

  test("sends the checked values in their order, [] for none checked", () => {
    expect(
      inputFromValues(listed, {
        segments: '["Currency","Equity"]',
        also: "[]",
      }),
    ).toEqual({
      ok: true,
      input: { segments: ["Equity", "Currency"], also: [] },
    });
    expect(inputFromValues(listed, { segments: "", also: "" })).toEqual({
      ok: true,
      input: { segments: [], also: null },
    });
  });

  test("gives back null and [] as they were", () => {
    for (const also of [null, []]) {
      const values = valuesFromInput(listed, { segments: ["Equity"], also });
      expect(inputFromValues(listed, values)).toEqual({
        ok: true,
        input: { segments: ["Equity"], also },
      });
    }
  });

  test("reads one value written alone as a list of it", () => {
    const values = valuesFromInput(listed, { segments: "Equity", also: null });
    expect(inputFromValues(listed, values)).toEqual({
      ok: true,
      input: { segments: ["Equity"], also: null },
    });
  });

  test("keeps an earlier value that is no longer listed, after the listed ones", () => {
    expect(
      inputFromValues(listed, { segments: '["Old","Equity"]', also: "" }),
    ).toEqual({ ok: true, input: { segments: ["Equity", "Old"], also: null } });
  });
});
