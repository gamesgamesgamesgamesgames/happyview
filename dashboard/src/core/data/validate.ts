import type { ValidationIssue } from "./types";

/**
 * A quick client-side check of a lexicon document, so the editor can pin
 * problems to lines before anything is sent. The instance's own check is the
 * authority (POST /admin/lexicons answers with `issues` in the same shape);
 * this covers the common mistakes and nothing the server doesn't also refuse.
 */

const NSID = /^[a-zA-Z]([a-zA-Z0-9-]{0,62})?(\.[a-zA-Z0-9]([a-zA-Z0-9-]{0,62})?)+(\.[a-zA-Z]([a-zA-Z0-9]{0,62})?)$/;
const PRIMARY = new Set(["record", "query", "procedure", "subscription"]);
const KNOWN_TYPES = new Set([
  ...PRIMARY,
  "object",
  "array",
  "string",
  "integer",
  "boolean",
  "bytes",
  "cid-link",
  "blob",
  "ref",
  "union",
  "unknown",
  "token",
  "params",
  "permission-set",
]);

export function isNsid(value: string): boolean {
  return value.length <= 317 && NSID.test(value);
}

const err = (path: string, message: string): ValidationIssue => ({ path, message, severity: "error" });
const warn = (path: string, message: string): ValidationIssue => ({ path, message, severity: "warning" });

const isObject = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

export function validateLexicon(doc: unknown, expectedId?: string): ValidationIssue[] {
  if (!isObject(doc)) return [err("", "A lexicon is a JSON object.")];
  const issues: ValidationIssue[] = [];

  if (doc.lexicon !== 1) issues.push(err("lexicon", "Must be 1."));
  if (typeof doc.id !== "string" || !isNsid(doc.id)) {
    issues.push(err("id", "Must be a valid NSID, such as com.example.getThing."));
  } else if (expectedId && doc.id !== expectedId) {
    issues.push(err("id", `Must stay ${expectedId}. To make a new lexicon, add one from the list.`));
  }

  if (!isObject(doc.defs) || Object.keys(doc.defs).length === 0) {
    issues.push(err("defs", "Needs at least one definition."));
    return issues;
  }

  for (const [name, def] of Object.entries(doc.defs)) {
    const path = `defs.${name}`;
    if (!isObject(def)) {
      issues.push(err(path, "Each definition is an object."));
      continue;
    }
    const type = def.type;
    if (typeof type !== "string" || !KNOWN_TYPES.has(type)) {
      issues.push(err(`${path}.type`, `Unknown type ${JSON.stringify(type)}.`));
      continue;
    }
    if (PRIMARY.has(type) && name !== "main") {
      issues.push(err(`${path}.type`, `A ${type} can only be the main definition.`));
    }
    if (type === "record") {
      const key = def.key;
      if (typeof key !== "string" || !(key === "tid" || key === "nsid" || key === "any" || key.startsWith("literal:"))) {
        issues.push(err(`${path}.key`, "Must be tid, nsid, any, or literal:<value>."));
      }
      if (!isObject(def.record) || def.record.type !== "object") {
        issues.push(err(`${path}.record`, "A record needs an object schema."));
      } else {
        checkObject(def.record, `${path}.record`, issues);
      }
    }
    if (type === "object") checkObject(def, path, issues);
    if (type === "subscription") {
      issues.push(warn(`${path}.type`, "HappyView doesn't serve subscriptions yet. It will be stored, with no endpoint."));
    }
    if (!/^[a-z][a-zA-Z0-9]*$/.test(name)) {
      issues.push(warn(path, "Definition names are usually camelCase."));
    }
  }
  return issues;
}

function checkObject(schema: Record<string, unknown>, path: string, issues: ValidationIssue[]) {
  const properties = isObject(schema.properties) ? schema.properties : {};
  for (const field of ["required", "nullable"] as const) {
    const list = schema[field];
    if (!Array.isArray(list)) continue;
    list.forEach((name, i) => {
      if (typeof name !== "string" || !(name in properties)) {
        issues.push(err(`${path}.${field}[${i}]`, `${JSON.stringify(name)} isn't one of this object's properties.`));
      }
    });
  }
  for (const [name, property] of Object.entries(properties)) {
    if (isObject(property) && property.type === "array" && !("items" in property)) {
      issues.push(warn(`${path}.properties.${name}`, "An array with no items accepts anything."));
    }
  }
}

export type ParseResult = { ok: true; value: unknown } | { ok: false; line: number; message: string };

/**
 * Parse editor text, reporting a syntax error by line. Engines word
 * JSON.parse errors differently and Safari's give no position, so on failure
 * a small scanner finds where the text stops being JSON.
 */
export function parseJson(text: string): ParseResult {
  try {
    return { ok: true, value: JSON.parse(text) };
  } catch {
    const offset = syntaxErrorOffset(text);
    return { ok: false, line: text.slice(0, offset).split("\n").length, message: "This isn't valid JSON." };
  }
}

/** The offset of the first character that can't continue a JSON document. */
export function syntaxErrorOffset(text: string): number {
  let i = 0;
  const ws = () => {
    while (i < text.length && " \t\n\r".includes(text[i]!)) i++;
  };
  const fail = (): never => {
    throw i;
  };
  const literal = (word: string) => {
    if (text.startsWith(word, i)) i += word.length;
    else fail();
  };
  const string = () => {
    i++;
    while (i < text.length && text[i] !== '"') {
      if (text[i] === "\\") i++;
      else if (text[i] === "\n") fail();
      i++;
    }
    if (i >= text.length) fail();
    i++;
  };
  const number = () => {
    const match = /^-?(0|[1-9]\d*)(\.\d+)?([eE][+-]?\d+)?/.exec(text.slice(i));
    if (!match) fail();
    i += match![0].length;
  };
  const value = (): void => {
    ws();
    const c = text[i];
    if (c === "{") {
      i++;
      ws();
      if (text[i] === "}") {
        i++;
        return;
      }
      for (;;) {
        ws();
        if (text[i] !== '"') fail();
        string();
        ws();
        if (text[i] !== ":") fail();
        i++;
        value();
        ws();
        if (text[i] === ",") {
          i++;
          continue;
        }
        if (text[i] === "}") {
          i++;
          return;
        }
        fail();
      }
    }
    if (c === "[") {
      i++;
      ws();
      if (text[i] === "]") {
        i++;
        return;
      }
      for (;;) {
        value();
        ws();
        if (text[i] === ",") {
          i++;
          continue;
        }
        if (text[i] === "]") {
          i++;
          return;
        }
        fail();
      }
    }
    if (c === '"') return string();
    if (c === "t") return literal("true");
    if (c === "f") return literal("false");
    if (c === "n") return literal("null");
    return number();
  };
  try {
    value();
    ws();
    return i < text.length ? i : text.length;
  } catch (at) {
    return typeof at === "number" ? at : 0;
  }
}

/**
 * The line a dotted path starts on in pretty-printed JSON (two-space indent,
 * as the editor formats it). Returns 1 when the path can't be followed, so
 * every issue still lands somewhere visible.
 */
export function lineForPath(text: string, path: string): number {
  if (!path) return 1;
  const lines = text.split("\n");
  const segments = path.split(".").flatMap((part) => {
    const match = /^([^[]+)((?:\[\d+\])*)$/.exec(part);
    if (!match) return [part];
    const indexes = [...match[2]!.matchAll(/\[(\d+)\]/g)].map((m) => Number(m[1]));
    return [match[1]!, ...indexes.map((n) => `#${n}`)];
  });

  let from = 0;
  let depth = 1;
  for (const segment of segments) {
    if (segment.startsWith("#")) {
      // An array entry: count entries at the next depth.
      const target = Number(segment.slice(1));
      const indent = "  ".repeat(depth);
      let seen = -1;
      let found = -1;
      for (let i = from + 1; i < lines.length; i++) {
        const line = lines[i]!;
        if (!line.startsWith(indent) && line.trim()) break;
        if (line.startsWith(indent) && !line.startsWith(indent + " ")) {
          seen++;
          if (seen === target) {
            found = i;
            break;
          }
        }
      }
      if (found === -1) return from + 1;
      from = found;
      depth++;
      continue;
    }
    const needle = `${"  ".repeat(depth)}${JSON.stringify(segment)}:`;
    let found = -1;
    for (let i = from; i < lines.length; i++) {
      if (lines[i]!.startsWith(needle)) {
        found = i;
        break;
      }
    }
    if (found === -1) return from + 1;
    from = found;
    depth++;
  }
  return from + 1;
}
