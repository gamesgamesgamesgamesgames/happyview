import { isValidNsid } from "@happyview/nsid";

// The `space:` scope grammar, as `SpacePermission::parse` in
// crates/happyview-scopes enforces it.

const KEYS = [
  "spaceType",
  "type",
  "authority",
  "skey",
  "collection",
  "action",
  "manage",
] as const;
const SPACE_ACTIONS = ["read", "read_self", "create", "update", "delete"];
const MANAGE_OPS = ["create", "update", "delete"];

function isNsidOrWildcard(value: string): boolean {
  return value === "*" || isValidNsid(value);
}

function isValidDid(value: string): boolean {
  return /^did:[a-z]+:[A-Za-z0-9._:%-]*[A-Za-z0-9._%-]$/.test(value);
}

function isValidRecordKey(value: string): boolean {
  return (
    value.length <= 512 &&
    value !== "." &&
    value !== ".." &&
    /^[A-Za-z0-9._:~-]+$/.test(value)
  );
}

/** Why the part of a `space:` scope after the prefix is invalid, or null. */
export function validateSpaceRest(rest: string): string | null {
  const q = rest.indexOf("?");
  const positional = q === -1 ? rest : rest.slice(0, q);
  const params = new URLSearchParams(q === -1 ? "" : rest.slice(q + 1));

  for (const key of new Set(params.keys())) {
    if (!(KEYS as readonly string[]).includes(key)) {
      return `unsupported space scope parameter: ${key}`;
    }
  }
  for (const key of ["spaceType", "type", "authority", "skey"]) {
    if (params.getAll(key).length > 1) {
      return `space scope ${key} may be given once`;
    }
  }

  const named = [
    positional,
    params.get("spaceType"),
    params.get("type"),
  ].filter((t): t is string => !!t);
  if (named.length === 0) return "space scope requires a space type or *";
  if (named.length > 1) return "space scope names its space type twice";
  const [spaceType] = named;
  if (!isNsidOrWildcard(spaceType)) return `invalid space type: ${spaceType}`;

  const authority = params.get("authority");
  if (
    authority !== null &&
    authority !== "self" &&
    authority !== "*" &&
    !isValidDid(authority)
  ) {
    return `invalid space authority: ${authority} — use a DID, self or *`;
  }

  const skey = params.get("skey");
  if (skey !== null && skey !== "*" && !isValidRecordKey(skey)) {
    return `invalid space key: ${skey}`;
  }

  const lists: [string, (v: string) => boolean][] = [
    ["collection", isNsidOrWildcard],
    ["action", (v) => SPACE_ACTIONS.includes(v)],
    ["manage", (v) => MANAGE_OPS.includes(v)],
  ];
  for (const [key, valid] of lists) {
    for (const value of params.getAll(key)) {
      if (valid(value)) continue;
      if (value.includes(",")) {
        return `space ${key} values are repeated parameters, not a comma-separated list — write ${value
          .split(",")
          .filter(Boolean)
          .map((v) => `${key}=${v}`)
          .join("&")}`;
      }
      return `invalid space ${key}: ${value || "(empty)"}`;
    }
  }
  return null;
}
