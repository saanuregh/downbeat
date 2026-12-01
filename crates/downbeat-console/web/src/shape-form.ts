// Builds a start form from a job's input shape, and turns the form's text back into input JSON.
// Pure, so it can be tested without a browser.
import type { Json } from "./types";

/** A job's input shape, as `JobView.input` carries it (the engine's `downbeat::Shape`). */
export interface Shape {
  type_name: string;
  fields?: FieldShape[];
}

export interface FieldShape {
  name: string;
  type_name: string;
  compared: boolean;
  /** An enum's values to pick from, as serde writes them; with `list`, each item's. */
  values?: string[];
  /** The field is a list (a Vec or a set) of `values`. */
  list?: boolean;
  /** The field's doc comment. */
  description?: string;
}

export type FieldKind =
  | "boolean"
  | "integer"
  | "number"
  | "date"
  | "time"
  | "datetime"
  | "text"
  | "choice"
  | "choices"
  | "json";

export interface FormField {
  name: string;
  typeName: string;
  kind: FieldKind;
  optional: boolean;
  /** For a choice or choices, the values to pick from; empty otherwise. */
  values: string[];
  description?: string;
}

/** The shape, when the value is one; null otherwise. */
export function asShape(value: unknown): Shape | null {
  if (typeof value !== "object" || value === null) return null;
  const shape = value as { type_name?: unknown; fields?: unknown };
  if (typeof shape.type_name !== "string") return null;
  const fields = Array.isArray(shape.fields)
    ? shape.fields.filter(
        (field): field is FieldShape =>
          typeof field === "object" &&
          field !== null &&
          typeof (field as FieldShape).name === "string" &&
          typeof (field as FieldShape).type_name === "string",
      )
    : [];
  return {
    type_name: shape.type_name,
    fields: fields.map(({ values, description, list, ...field }) => ({
      ...field,
      ...(list === true ? { list } : {}),
      ...(Array.isArray(values) &&
      values.every((item) => typeof item === "string")
        ? { values }
        : {}),
      ...(typeof description === "string" ? { description } : {}),
    })),
  };
}

const integers = new Set([
  "i8",
  "i16",
  "i32",
  "i64",
  "i128",
  "isize",
  "u8",
  "u16",
  "u32",
  "u64",
  "u128",
  "usize",
]);

/** The last path segment of a Rust type with no spaces: "chrono::NaiveDate" → "NaiveDate". */
function baseName(typeName: string): string {
  const compact = typeName.replaceAll(" ", "");
  const generic = compact.indexOf("<");
  const head = generic === -1 ? compact : compact.slice(0, generic);
  const segments = head.split("::");
  const last = segments[segments.length - 1] ?? head;
  return generic === -1 ? last : last + compact.slice(generic);
}

/** The type inside an `Option`, and whether there was one. */
function unwrapOption(typeName: string): { type: string; optional: boolean } {
  const type = baseName(typeName);
  const option = /^Option<(.*)>$/.exec(type);
  return option?.[1] === undefined
    ? { type, optional: false }
    : { type: baseName(option[1]), optional: true };
}

/** How a field of this Rust type is edited. */
export function fieldFor(field: FieldShape): FormField {
  const { type, optional } = unwrapOption(field.type_name);
  const values = field.values ?? [];
  let kind: FieldKind = "json";
  if (values.length > 0) kind = field.list === true ? "choices" : "choice";
  else if (type === "bool") kind = "boolean";
  else if (integers.has(type)) kind = "integer";
  else if (type === "f32" || type === "f64") kind = "number";
  else if (type === "NaiveDate") kind = "date";
  else if (type === "NaiveTime") kind = "time";
  else if (/^DateTime<.*>$/.test(type)) kind = "datetime";
  else if (
    type === "String" ||
    type === "&str" ||
    type === "str" ||
    type === "Uuid" ||
    type === "char"
  ) {
    kind = "text";
  }
  return {
    name: field.name,
    typeName: field.type_name,
    kind,
    optional,
    values,
    ...(field.description === undefined
      ? {}
      : { description: field.description }),
  };
}

/** The field's type in plain words, such as "date, optional" or "one of 5". */
export function typeWords(field: FormField): string {
  const { type } = unwrapOption(field.typeName);
  const words: Record<FieldKind, string> = {
    boolean: "yes or no",
    integer: type.startsWith("u") ? "whole number, 0 or more" : "whole number",
    number: "number",
    date: "date",
    time: "time",
    datetime: "date and time",
    text: type === "Uuid" ? "ID" : "text",
    choice: `one of ${field.values.length}`,
    choices: `any of ${field.values.length}`,
    json: type.startsWith("Vec<") ? "JSON list" : "JSON",
  };
  return words[field.kind] + (field.optional ? ", optional" : "");
}

/** The fields of the form, or an empty list when the shape has none (use a JSON box then). */
export function formFields(shape: Shape | null): FormField[] {
  return (shape?.fields ?? []).map(fieldFor);
}

/** The form's text for each field, taken from an earlier input. */
export function valuesFromInput(
  fields: FormField[],
  input: Json | null | undefined,
): Record<string, string> {
  const source =
    typeof input === "object" && input !== null && !Array.isArray(input)
      ? input
      : {};
  const values: Record<string, string> = {};
  for (const field of fields) {
    const value = source[field.name];
    if (value === undefined || value === null)
      values[field.name] = field.kind === "boolean" ? "false" : "";
    else if (field.kind === "json" || typeof value === "object")
      values[field.name] = JSON.stringify(value);
    else values[field.name] = String(value);
  }
  return values;
}

export type Built =
  { ok: true; input: Json } | { ok: false; errors: Record<string, string> };

/** The input JSON from the form's text, or a sentence per field that cannot be read. */
export function inputFromValues(
  fields: FormField[],
  values: Record<string, string>,
): Built {
  const input: { [key: string]: Json } = {};
  const errors: Record<string, string> = {};
  for (const field of fields) {
    const text = (values[field.name] ?? "").trim();
    if (field.kind === "choices") {
      // Empty text is a list never set: null for an Option, so a restart keeps `null` and `[]`
      // apart; once a box is touched the text is an array, and none checked is `[]`.
      const picked = pickedValues(field, text);
      if (picked === null) errors[field.name] = "Choose from the list.";
      else input[field.name] = text === "" && field.optional ? null : picked;
      continue;
    }
    if (text === "" && field.kind !== "boolean") {
      if (field.optional) input[field.name] = null;
      else if (field.kind === "text") input[field.name] = "";
      else if (field.kind === "choice") errors[field.name] = "Choose one.";
      else errors[field.name] = "Required.";
      continue;
    }
    switch (field.kind) {
      case "boolean":
        input[field.name] = text === "true";
        break;
      case "integer":
        if (/^-?\d+$/.test(text)) input[field.name] = Number(text);
        else errors[field.name] = "A whole number.";
        break;
      case "number":
        if (text !== "" && Number.isFinite(Number(text)))
          input[field.name] = Number(text);
        else errors[field.name] = "A number.";
        break;
      case "date":
        if (/^\d{4}-\d{2}-\d{2}$/.test(text)) input[field.name] = text;
        else errors[field.name] = "A date as YYYY-MM-DD.";
        break;
      case "datetime":
        if (!Number.isNaN(Date.parse(text)))
          input[field.name] = new Date(text).toISOString();
        else errors[field.name] = "A time such as 2026-11-20T08:00:00Z.";
        break;
      case "time":
        if (/^\d{2}:\d{2}$/.test(text)) input[field.name] = `${text}:00`;
        else if (/^\d{2}:\d{2}:\d{2}$/.test(text)) input[field.name] = text;
        else errors[field.name] = "A time as HH:MM.";
        break;
      case "text":
        input[field.name] = values[field.name] ?? "";
        break;
      case "choice":
        input[field.name] = text;
        break;
      case "json":
        try {
          input[field.name] = JSON.parse(text) as Json;
        } catch {
          errors[field.name] = "Valid JSON.";
        }
        break;
    }
  }
  return Object.keys(errors).length > 0
    ? { ok: false, errors }
    : { ok: true, input };
}

/**
 * The checked values of a list field, from its form text (a JSON array): the listed values first,
 * in their order, then any earlier value no longer listed. Null when the text is not such an
 * array.
 */
export function pickedValues(field: FormField, text: string): string[] | null {
  let parsed: unknown = [];
  try {
    if (text !== "") parsed = JSON.parse(text);
  } catch {
    // An earlier input from before the field was a list: one bare value.
    parsed = [text];
  }
  if (typeof parsed === "string") parsed = [parsed];
  if (
    !Array.isArray(parsed) ||
    !parsed.every((item) => typeof item === "string")
  )
    return null;
  const checked = new Set(parsed as string[]);
  return [
    ...field.values.filter((value) => checked.has(value)),
    ...[...checked].filter((value) => !field.values.includes(value)),
  ];
}

/** Parses the JSON box used when the shape has no fields; an empty box is null. */
export function inputFromJsonText(text: string): Built {
  if (text.trim() === "") return { ok: true, input: null };
  try {
    return { ok: true, input: JSON.parse(text) as Json };
  } catch (error) {
    return {
      ok: false,
      errors: {
        input: error instanceof Error ? error.message : "Not valid JSON.",
      },
    };
  }
}
