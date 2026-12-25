import { isNsid } from "../../data/validate";

/**
 * A linked repo's scopes, in the grammar HappyView's src/linked_repos/scope.rs
 * enforces. Scopes can't change once a grant exists, so the builder checks
 * each before it's sent.
 */

export const REPO_ACTIONS = ["create", "update", "delete"] as const;
export type RepoAction = (typeof REPO_ACTIONS)[number];

/** The prefixes the instance takes, with a hint for each value. */
export const SCOPE_PREFIXES = [
  { value: "repo", hint: "com.example.note" },
  { value: "blob", hint: "image/* or */*" },
  { value: "rpc", hint: "* or com.example.doThing" },
  { value: "space", hint: "com.example.forum?authority=*&action=read" },
  { value: "identity", hint: "*" },
  { value: "account", hint: "email" },
  { value: "transition", hint: "generic or chat.bsky" },
  { value: "include", hint: "com.example.permissionSet" },
] as const;

/** Every grant asks for it: an authorization server refuses a request without it. */
export const BASE_SCOPE = "atproto";

export type ScopeRow = { prefix: string; rest: string; actions: RepoAction[] };
export const BLANK_ROW: ScopeRow = { prefix: "repo", rest: "", actions: [] };

/** Publishing writes with create and update, and unpublishing deletes, as src/lexicon_publishing/target.rs checks. */
export const PUBLISHING_PRESET: ScopeRow = { prefix: "repo", rest: "com.atproto.lexicon.schema", actions: ["create", "update", "delete"] };

const SPACE_KEYS = ["spaceType", "type", "authority", "skey", "collection", "action", "manage"];
const SPACE_ACTIONS = ["read", "read_self", "create", "update", "delete"];
const MANAGE_OPS = ["create", "update", "delete"];

const nsidOrAny = (value: string) => value === "*" || isNsid(value);
const isDid = (value: string) => /^did:[a-z]+:[A-Za-z0-9._:%-]*[A-Za-z0-9._%-]$/.test(value);
const isRecordKey = (value: string) => value.length <= 512 && value !== "." && value !== ".." && /^[A-Za-z0-9._:~-]+$/.test(value);

function splitQuery(rest: string): [string, string | null] {
  const i = rest.indexOf("?");
  return i === -1 ? [rest, null] : [rest.slice(0, i), rest.slice(i + 1)];
}

/** Actions are repeated parameters: `?action=create,update` is one unknown action, refused by the PDS. */
const commaFix = (key: string, value: string) =>
  `Repeat ${key} instead of listing with commas: ${value
    .split(",")
    .filter(Boolean)
    .map((v) => `${key}=${v}`)
    .join("&")}.`;

export const orderActions = (actions: readonly string[]): RepoAction[] => REPO_ACTIONS.filter((a) => actions.includes(a));

function repoProblem(rest: string): string | null {
  const [target, query] = splitQuery(rest);
  if (!target) return "Name a collection, or *.";
  if (target !== "*" && !isNsid(target)) return `${target} isn't an NSID.`;
  if (query === null) return null;
  const params = new URLSearchParams(query);
  if ([...params.keys()].some((key) => key !== "action")) return `A repo scope takes only action, not ${query}.`;
  const actions = params.getAll("action");
  if (actions.length === 0) return "List at least one action.";
  for (const action of actions) {
    if ((REPO_ACTIONS as readonly string[]).includes(action)) continue;
    return action.includes(",") ? commaFix("action", action) : `${action} isn't an action. Use create, update, or delete.`;
  }
  return null;
}

function blobProblem(rest: string): string | null {
  const [target] = splitQuery(rest);
  const [type, subtype] = target.split("/");
  return type && subtype ? null : "Use a type and subtype, such as image/*.";
}

function spaceProblem(rest: string): string | null {
  const [positional, query] = splitQuery(rest);
  const params = new URLSearchParams(query ?? "");
  const unknown = [...params.keys()].find((key) => !SPACE_KEYS.includes(key));
  if (unknown) return `A space scope doesn't take ${unknown}.`;
  const repeated = ["spaceType", "type", "authority", "skey"].find((key) => params.getAll(key).length > 1);
  if (repeated) return `Give ${repeated} once.`;
  const named = [positional, params.get("spaceType"), params.get("type")].filter((t): t is string => Boolean(t));
  if (named.length === 0) return "Name a space type, or *.";
  if (named.length > 1) return "The space type is named twice.";
  if (!nsidOrAny(named[0]!)) return `${named[0]} isn't a space type.`;
  const authority = params.get("authority");
  if (authority !== null && authority !== "self" && authority !== "*" && !isDid(authority)) return `${authority} isn't an authority. Use a DID, self, or *.`;
  const skey = params.get("skey");
  if (skey !== null && skey !== "*" && !isRecordKey(skey)) return `${skey} isn't a space key.`;
  const lists: [string, string, (v: string) => boolean][] = [
    ["collection", "a collection", nsidOrAny],
    ["action", "an action", (v) => SPACE_ACTIONS.includes(v)],
    ["manage", "a manage operation", (v) => MANAGE_OPS.includes(v)],
  ];
  for (const [key, noun, valid] of lists) {
    const bad = params.getAll(key).find((v) => !valid(v));
    if (bad !== undefined) return bad.includes(",") ? commaFix(key, bad) : `${bad || "An empty value"} isn't ${noun}.`;
  }
  return null;
}

/** What's wrong with one scope, or null. */
export function scopeProblem(scope: string): string | null {
  if (scope === BASE_SCOPE) return null;
  const sep = scope.indexOf(":");
  if (sep === -1) return `${scope} isn't a scope.`;
  const prefix = scope.slice(0, sep);
  const rest = scope.slice(sep + 1);
  if (prefix === "repo") return repoProblem(rest);
  if (prefix === "blob") return blobProblem(rest);
  if (prefix === "space") return spaceProblem(rest);
  if (SCOPE_PREFIXES.some((p) => p.value === prefix)) return rest ? null : `Give the ${prefix} scope a value.`;
  return `${prefix} isn't a scope prefix.`;
}

/** A row as its scope; empty for a blank row. A repo row writes its actions as repeated parameters, unless its value has a query of its own. */
export function rowScope({ prefix, rest, actions }: ScopeRow): string {
  const value = rest.trim();
  if (!value) return "";
  if (prefix !== "repo" || value.includes("?")) return `${prefix}:${value}`;
  const picked = orderActions(actions);
  return picked.length ? `repo:${value}?${picked.map((a) => `action=${a}`).join("&")}` : `repo:${value}`;
}

/** Update without create can't put_record, which upserts, unless the script always passes a swap_cid. */
export const cannotUpsert = (row: ScopeRow) => row.prefix === "repo" && row.actions.includes("update") && !row.actions.includes("create");

/**
 * What's wrong with a row, or null. A repo row must pick its actions: the
 * bare form grants all three, which nobody picking boxes means.
 */
export function rowProblem(row: ScopeRow): string | null {
  const scope = rowScope(row);
  if (!scope) return null;
  if (row.prefix === "repo" && orderActions(row.actions).length === 0 && !row.rest.includes("?")) return "Pick at least one action.";
  return scopeProblem(scope);
}

/** A scope as a row. A pasted repo `?action=` list moves into the boxes. */
export function scopeRow(scope: string): ScopeRow | null {
  if (scope === BASE_SCOPE) return null;
  const sep = scope.indexOf(":");
  if (sep === -1) return { ...BLANK_ROW, rest: scope };
  const prefix = scope.slice(0, sep);
  const rest = scope.slice(sep + 1);
  if (prefix === "repo") {
    const [target, query] = splitQuery(rest);
    const params = new URLSearchParams(query ?? "");
    const actions = params.getAll("action");
    if (query !== null && [...params.keys()].every((k) => k === "action") && actions.length > 0 && actions.every((a) => (REPO_ACTIONS as readonly string[]).includes(a))) {
      return { prefix, rest: target, actions: orderActions(actions) };
    }
  }
  return SCOPE_PREFIXES.some((p) => p.value === prefix) ? { prefix, rest, actions: [] } : { ...BLANK_ROW, rest: scope };
}

export const scopeRows = (text: string): ScopeRow[] =>
  text
    .split(/\s+/)
    .filter(Boolean)
    .map(scopeRow)
    .filter((row): row is ScopeRow => row !== null);

/** The grant's scopes as sent: `atproto` first, then each row's, without repeats. */
export const builtScopes = (rows: ScopeRow[]): string => [...new Set([BASE_SCOPE, ...rows.map(rowScope).filter(Boolean)])].join(" ");

/** Whether every action the preset asks for is already granted. */
export const presetApplied = (rows: ScopeRow[], preset: ScopeRow): boolean =>
  rows.some((r) => r.prefix === preset.prefix && r.rest.trim() === preset.rest && preset.actions.every((a) => r.actions.includes(a)));

/** The rows with the preset added, widening a row that already names its collection. */
export function withPreset(rows: ScopeRow[], preset: ScopeRow): ScopeRow[] {
  const kept = rows.filter((r) => r.rest.trim());
  const i = kept.findIndex((r) => r.prefix === preset.prefix && r.rest.trim() === preset.rest);
  if (i === -1) return [...kept, { ...preset }];
  return kept.map((r, j) => (j === i ? { ...r, actions: orderActions([...r.actions, ...preset.actions]) } : r));
}

/** What's wrong with the whole grant, or null: a bad row, or nothing beyond atproto. */
export function grantProblem(rows: ScopeRow[]): string | null {
  const bad = rows.map(rowProblem).find(Boolean);
  if (bad) return bad;
  return builtScopes(rows) === BASE_SCOPE ? "Add a scope: with only atproto, the grant can't read or write anything." : null;
}
