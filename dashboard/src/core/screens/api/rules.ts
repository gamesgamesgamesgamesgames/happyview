import type { ListPageQuery } from "../../data/api";
import type { AdminApiKey, Permission, XrpcProxy } from "../../data/types";
import type { FilterDef, ListState, SortField } from "@happyview/design-system/behaviors";

/**
 * The permissions to offer when the instance can't list its own
 * (GET /admin/permissions), as the admin API names them.
 */
export const KEY_PERMISSIONS = [
  "lexicons:read",
  "lexicons:create",
  "lexicons:delete",
  "lexicons:publish",
  "records:read",
  "records:delete",
  "scripts:read",
  "scripts:manage",
  "backfill:read",
  "backfill:create",
  "jobs:read",
  "stats:read",
  "metrics:read",
  "events:read",
];

/** Permissions grouped by category, in the instance's order. */
export function byCategory(permissions: Permission[]): [string, Permission[]][] {
  const groups = new Map<string, Permission[]>();
  for (const p of permissions) groups.set(p.category, [...(groups.get(p.category) ?? []), p]);
  return [...groups];
}

/** What to offer when the instance can't list its permissions. */
export const FALLBACK_PERMISSIONS: Permission[] = KEY_PERMISSIONS.map((key) => ({ key, name: key, description: "", category: "Permissions" }));

export const PROXY_MODES: { value: XrpcProxy["mode"]; label: string; description: string }[] = [
  { value: "disabled", label: "Disabled", description: "Block all proxy requests. Only locally registered lexicons are served." },
  { value: "open", label: "Open", description: "Proxy all unrecognized NSIDs to their resolved authority. This is the default." },
  { value: "allowlist", label: "Allowlist", description: "Only proxy NSIDs that match a pattern below. Everything else returns 403." },
  { value: "blocklist", label: "Blocklist", description: "Proxy all NSIDs except those that match a pattern below." },
];

export const ROUTING: { value: XrpcProxy["routing"]; label: string; description: string; caveat: string }[] = [
  {
    value: "authority",
    label: "Lexicon authority",
    description: "Resolve the NSID's authority through DNS and forward the call there, unauthenticated.",
    caveat: "Repo methods reach the lexicon's publisher, which can't see users' repos, so they're refused.",
  },
  {
    value: "serviceproxy",
    label: "Service proxy",
    description: "Forward the call to the caller's own PDS, authenticated as them.",
    caveat: "An anonymous caller gets 401. An atproto-proxy header is passed through.",
  },
];

/**
 * What's wrong with a proxy pattern, or null (HappyView's rule: an NSID,
 * three segments or more, or a prefix of two or more ending .*).
 */
export function proxyPatternProblem(pattern: string): string | null {
  const p = pattern.trim();
  if (!p) return null;
  const prefix = p.endsWith(".*");
  const body = prefix ? p.slice(0, -2) : p;
  if (body.includes("*")) return `${p}: a wildcard only works as a trailing .*`;
  const segments = body.split(".");
  if (segments.some((s) => !s)) return `${p}: a segment is empty`;
  if (segments.some((s) => !/^[A-Za-z0-9-]+$/.test(s))) return `${p}: use letters, digits and hyphens`;
  if (prefix && segments.length < 2) return `${p}: needs at least two segments before .*`;
  if (!prefix && segments.length < 3) return `${p}: an exact NSID has at least three segments`;
  return null;
}

/** Patterns typed or pasted with commas, semicolons or spaces between them, one per entry. */
export function splitPatterns(text: string): string[] {
  return text
    .split(/[\s,;]+/)
    .map((s) => s.trim())
    .filter(Boolean);
}

/** What a save sends: a mode without patterns keeps the stored ones rather than sending none. */
export function proxyToSave(draft: XrpcProxy, stored: XrpcProxy): XrpcProxy {
  const listed = draft.mode === "allowlist" || draft.mode === "blocklist";
  return { ...draft, nsids: listed ? draft.nsids : stored.nsids };
}

const keyTime = (iso: string | null) => (iso ? Date.parse(iso) : undefined);

export const KEY_SORTS: SortField<AdminApiKey>[] = [
  { id: "name", label: "Name", get: (k) => k.name.toLowerCase() },
  { id: "created", label: "Created", get: (k) => keyTime(k.createdAt) },
  { id: "used", label: "Last used", get: (k) => keyTime(k.lastUsedAt) },
];

export function keyFilters(keys: AdminApiKey[], chosen?: string): FilterDef<AdminApiKey>[] {
  const permissions = [...new Set([...keys.flatMap((k) => k.permissions), ...(chosen ? [chosen] : [])])].sort();
  return [
    {
      kind: "choice",
      id: "status",
      label: "Status",
      options: [
        { value: "live", label: "Live" },
        { value: "revoked", label: "Revoked" },
      ],
      get: (k) => (k.revokedAt ? "revoked" : "live"),
    },
    { kind: "choice", id: "permission", label: "Permission", options: permissions.map((p) => ({ value: p, label: p })), get: (k) => k.permissions },
    { kind: "dates", id: "created", label: "Created", get: (k) => k.createdAt },
    { kind: "dates", id: "used", label: "Last used", get: (k) => k.lastUsedAt ?? undefined },
  ];
}

export function matchesKey(k: AdminApiKey, query: string): boolean {
  const q = query.trim().toLowerCase();
  return !q || [k.name, k.prefix].some((v) => v.toLowerCase().includes(q));
}

/** What the instance is asked for once it pages the list (happyview#612). */
export function keyQuery(query: string, list: ListState): ListPageQuery {
  const status = list.filters.status?.choice;
  return {
    q: query.trim() || undefined,
    filters: { revoked: status ? String(status === "revoked") : undefined, permission: list.filters.permission?.choice },
    sort: ({ name: "name", created: "created_at", used: "last_used_at" } as Record<string, string>)[list.sort] ?? "created_at",
    dir: list.descending ? "desc" : "asc",
  };
}
