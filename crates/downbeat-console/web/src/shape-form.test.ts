import { describe, expect, test } from "bun:test";
import {
  asShape,
  formFields,
  inputFromJsonText,
  inputFromValues,
  typeWords,
  valuesFromInput,
} from "./shape-form";
import type { Json } from "./types";

// Each schema below is what the engine's `schema_of` writes for the shape beside it, as
// `JobView.input_schema` carries it.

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
const schema: Json = {
  title: "CandleInput",
  type: "object",
  properties: {
    day: { type: "string", format: "date" },
    exchange: { type: "string" },
    limit: { anyOf: [{ type: "integer", minimum: 0 }, { type: "null" }] },
    force: { type: "boolean" },
    symbols: { type: "array", items: { type: "string" } },
    since: { type: "string", format: "date-time" },
    ratio: { type: "number" },
  },
  required: ["day", "exchange", "force", "symbols", "since", "ratio"],
};

/** A struct of one field, `x`, of this type and schema. */
const one = (type_name: string, fieldSchema: Json, values?: string[]) =>
  formFields(
    asShape({
      type_name: "One",
      fields: [{ name: "x", type_name, compared: true, values }],
    }),
    { type: "object", properties: { x: fieldSchema } },
  );

describe("formFields", () => {
  test("chooses an editor from the input's JSON Schema", () => {
    const kinds = formFields(asShape(shape), schema).map((field) => [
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

  test("reads an optional field from its schema, whatever the type is written as", () => {
    expect(
      one("Option < chrono::NaiveDate >", {
        anyOf: [{ type: "string", format: "date" }, { type: "null" }],
      })[0],
    ).toMatchObject({ kind: "date", optional: true });
  });

  test("gives the integer, character and text types the engine knows their editors", () => {
    expect(one("i128", { type: "integer" })[0]?.kind).toBe("integer");
    expect(one("u128", { type: "integer", minimum: 0 })[0]?.kind).toBe(
      "integer",
    );
    expect(
      one("char", { type: "string", minLength: 1, maxLength: 1 })[0]?.kind,
    ).toBe("text");
    expect(one("& str", { type: "string" })[0]?.kind).toBe("text");
  });

  test("edits a nested struct, a type it does not know, or a missing schema as JSON", () => {
    expect(one("Lopsided", {})[0]).toMatchObject({
      kind: "json",
      optional: false,
    });
    expect(
      one("Option<Lopsided>", { anyOf: [{}, { type: "null" }] })[0],
    ).toMatchObject({ kind: "json", optional: true });
    const unschemed = formFields(asShape(shape), null);
    expect(unschemed.map((field) => field.kind)).toEqual(Array(7).fill("json"));
  });

  test("keeps the shape's order and descriptions", () => {
    const fields = formFields(
      asShape({
        type_name: "Pair",
        fields: [
          { name: "zeta", type_name: "bool", compared: true },
          {
            name: "alpha",
            type_name: "i32",
            compared: true,
            description: "The first.",
          },
        ],
      }),
      {
        type: "object",
        properties: { alpha: { type: "integer" }, zeta: { type: "boolean" } },
      },
    );
    expect(fields.map((field) => [field.name, field.kind])).toEqual([
      ["zeta", "boolean"],
      ["alpha", "integer"],
    ]);
    expect(fields[1]?.description).toBe("The first.");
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
    expect(
      formFields(asShape({ type_name: "serde_json::Value" }), {
        title: "serde_json::Value",
      }),
    ).toEqual([]);
  });
});

describe("a form from a shape", () => {
  const fields = formFields(asShape(shape), schema);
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
    {
      type: "object",
      properties: {
        market: {
          type: "string",
          enum: ["nse", "bse"],
          description: "The market whose files to read.",
        },
        compare_with: {
          anyOf: [{ type: "string", enum: ["nse", "bse"] }, { type: "null" }],
        },
        at: { type: "string", format: "time" },
      },
    },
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

const words = (type_name: string, fieldSchema: Json, values?: string[]) => {
  const [field] = one(type_name, fieldSchema, values);
  return field && typeWords(field);
};

describe("typeWords", () => {
  test("says each type in plain words", () => {
    expect(words("bool", { type: "boolean" })).toBe("yes or no");
    expect(words("u32", { type: "integer", minimum: 0 })).toBe(
      "whole number, 0 or more",
    );
    expect(words("i64", { type: "integer" })).toBe("whole number");
    expect(words("f64", { type: "number" })).toBe("number");
    expect(words("String", { type: "string" })).toBe("text");
    expect(words("chrono::NaiveDate", { type: "string", format: "date" })).toBe(
      "date",
    );
    expect(words("NaiveTime", { type: "string", format: "time" })).toBe("time");
    expect(
      words("DateTime<Utc>", { type: "string", format: "date-time" }),
    ).toBe("date and time");
    expect(words("uuid::Uuid", { type: "string", format: "uuid" })).toBe("ID");
    expect(
      words("Market", { type: "string", enum: ["nse", "bse"] }, ["nse", "bse"]),
    ).toBe("one of 2");
    expect(
      words("Option<NaiveDate>", {
        anyOf: [{ type: "string", format: "date" }, { type: "null" }],
      }),
    ).toBe("date, optional");
    expect(
      words("Vec<String>", { type: "array", items: { type: "string" } }),
    ).toBe("JSON list");
    expect(words("Lopsided", {})).toBe("JSON");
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
    {
      type: "object",
      properties: {
        segments: {
          type: "array",
          items: { type: "string", enum: ["Equity", "Currency"] },
        },
        also: {
          anyOf: [
            {
              type: "array",
              items: { type: "string", enum: ["Equity", "Currency"] },
            },
            { type: "null" },
          ],
        },
      },
    },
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
