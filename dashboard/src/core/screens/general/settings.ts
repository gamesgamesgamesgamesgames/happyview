import type { DbInfo, InstanceSetting } from "../../data/types";
import { NO_POLICY, type CorePolicy } from "../../dom/host";
import type { GeneralTab } from "../../routes";

export const GENERAL_TAB_LABELS: Record<GeneralTab, string> = {
  settings: "Instance Settings",
  "feature-flags": "Additional Features",
};

export type Kind = "text" | "url" | "number" | "boolean";
/** The whole numbers a number setting takes. */
type Bounds = { min: number; max: number };
/** What a switch stores, where it isn't `true` and `false`. */
type Switch = { on: string; off: string };
const TRUE_FALSE: Switch = { on: "true", off: "false" };

/** What each script limit is when nothing sets it. A test in HappyView's src/lua/limits.rs pins these to its own. */
export const SCRIPT_LIMIT_DEFAULTS = {
  script_instruction_limit: "1000000",
  script_wall_clock_seconds: "10",
  script_request_seconds: "30",
};

/** The script limits HappyView takes, pinned by the same test. */
export const SCRIPT_LIMIT_BOUNDS = {
  script_instruction_limit: { min: 1000, max: 1000000000 },
  script_wall_clock_seconds: { min: 1, max: 300 },
  script_request_seconds: { min: 1, max: 300 },
};

type KnownSetting = { group: string; key: string; label: string; kind: Kind; help?: string; fallback?: string; byDefault?: string; bounds?: Bounds; switch?: Switch };

/** The settings HappyView documents, in the order they're shown, by group. `fallback` is the default when nothing is set. */
// Labels and help in Trezy's words (walk, Dec 3). A field with a default shows "default" until it's set.
export const KNOWN_SETTINGS: KnownSetting[] = [
  { group: "identity", key: "app_name", label: "App name", kind: "text", help: "Shown on the sign-in consent screen." },
  { group: "identity", key: "client_uri", label: "Public URL", kind: "url" },
  { group: "identity", key: "logo_uri", label: "Logo URL", kind: "url" },
  { group: "identity", key: "tos_uri", label: "Terms of service URL", kind: "url" },
  { group: "identity", key: "policy_uri", label: "Privacy policy URL", kind: "url" },
  { group: "backfill", key: "backfill_concurrent_pds", label: "Concurrent PDS connections", kind: "number", help: "Default: 10.", byDefault: "10" },
  { group: "backfill", key: "backfill_concurrent_dids_per_pds", label: "Concurrent repo requests (per PDS)", kind: "number", help: "Default: 3.", byDefault: "3" },
  { group: "backfill", key: "backfill_concurrent_resolution", label: "Concurrent DID lookups", kind: "number", help: "Default: 100.", byDefault: "100" },
  { group: "backfill", key: "backfill_retention_days", label: "Job detail retention", kind: "number", help: "Default: 28. Set to 0 to keep details forever.", byDefault: "28" },
  { group: "logging", key: "script_metrics_enabled", label: "Script metrics", kind: "boolean", help: "Default: on.", fallback: "true" },
  { group: "logging", key: "verbose_event_logging", label: "Verbose event log", kind: "boolean", help: "Logs every record and script run. For debugging.", fallback: "false" },
  { group: "logging", key: "event_log_retention_days", label: "Event log retention", kind: "number", help: "Default: 30. Set to 0 to keep entries forever.", byDefault: "30" },
  {
    group: "logging",
    key: "space_access_log_retention_days",
    label: "Space access log retention",
    kind: "number",
    help: "Days to keep records of space access, such as grants and the reads made under them. Set to 0 to keep them forever. Default: forever while event log retention is 0, else 365.",
    byDefault: "365",
  },
  {
    group: "scripts",
    key: "script_instruction_limit",
    label: "Instruction limit",
    kind: "number",
    help: "Lua instructions a script may run before it times out. Jobs are exempt. Default: 1,000,000.",
    byDefault: SCRIPT_LIMIT_DEFAULTS.script_instruction_limit,
    bounds: SCRIPT_LIMIT_BOUNDS.script_instruction_limit,
  },
  {
    group: "scripts",
    key: "script_wall_clock_seconds",
    label: "Run time (seconds)",
    kind: "number",
    help: "How long a script may run, not counting time spent waiting on HappyView. Jobs are exempt. Default: 10.",
    byDefault: SCRIPT_LIMIT_DEFAULTS.script_wall_clock_seconds,
    bounds: SCRIPT_LIMIT_BOUNDS.script_wall_clock_seconds,
  },
  {
    group: "scripts",
    key: "script_request_seconds",
    label: "Request time (seconds)",
    kind: "number",
    help: "How long a query or procedure's script may take in all before the request times out. Default: 30.",
    byDefault: SCRIPT_LIMIT_DEFAULTS.script_request_seconds,
    bounds: SCRIPT_LIMIT_BOUNDS.script_request_seconds,
  },
  {
    group: "rate limits",
    key: "xrpc_caller_budgets",
    label: "Per-caller budgets",
    kind: "boolean",
    help: "Gives each caller without an API client its own rate budget: a signed-in user's, else one per address. Off, they share one.",
    fallback: "shared",
    switch: { on: "per_caller", off: "shared" },
  },
  {
    group: "spaces",
    key: "space_inspector_max_grant_minutes",
    label: "Longest inspector access (minutes)",
    kind: "number",
    help: "The longest a moderator can ask to inspect a space for. Default: 60.",
    byDefault: "60",
    bounds: { min: 5, max: 525600 },
  },
];

/** The connections backfills open with this concurrency, as HappyView sizes their pool (src/db.rs). */
export function backfillConnections({ pds, dids, resolution }: { pds: number; dids: number; resolution: number }, backend: string): number {
  return Math.min(pds * dids + resolution + 4, backend === "postgres" ? 256 : 16);
}

/** The database connections this concurrency needs in all, against what the database allows; null where it doesn't say. */
export function connectionBudget(concurrency: { pds: number; dids: number; resolution: number }, info: DbInfo | null): { needed: number; allowed: number; backfill: number } | null {
  if (!info?.serverMaxConnections) return null;
  const backfill = backfillConnections(concurrency, info.backend);
  return { needed: backfill + info.mainPoolSize, allowed: info.serverMaxConnections, backfill };
}

/** Stored by the logo upload, and shown as the logo rather than as values. */
export const LOGO_KEYS = new Set(["logo_data", "logo_content_type"]);

/** The uploaded logo, as an image address, or null. */
export function uploadedLogo(list: InstanceSetting[]): string | null {
  const data = list.find((s) => s.key === "logo_data")?.value;
  const type = list.find((s) => s.key === "logo_content_type")?.value;
  return data && type?.startsWith("image/") ? `data:${type};base64,${data}` : null;
}

/** The most days a retention setting takes (HappyView's MAX_RETENTION_DAYS: 100 years). */
const MAX_RETENTION_DAYS = 36_500;

/**
 * What's wrong with a value before it's sent, or null. The instance checks
 * retention and booleans itself, but not concurrency (0 stalls a backfill)
 * or URLs (a bad one goes into the OAuth client metadata).
 */
export function settingProblem(
  key: string,
  kind: Kind,
  value: string,
  { bounds, httpsOnly = false, switch: values = TRUE_FALSE }: { bounds?: Bounds; httpsOnly?: boolean; switch?: Switch } = {},
): string | null {
  const v = value.trim();
  if (kind === "boolean") return v === values.on || v === values.off ? null : "Choose on or off.";
  if (!v) return "Give it a value, or use Reset.";
  if (kind === "number") {
    if (!/^\d+$/.test(v)) return "Use a whole number.";
    const n = Number(v);
    if (bounds) return n >= bounds.min && n <= bounds.max ? null : `Use ${bounds.min.toLocaleString("en-US")} to ${bounds.max.toLocaleString("en-US")}.`;
    if (key.endsWith("_days")) return n <= MAX_RETENTION_DAYS ? null : `Keep it to ${MAX_RETENTION_DAYS} days or fewer, or 0 to keep forever.`;
    return n >= 1 ? null : "Use 1 or more.";
  }
  if (kind === "url") {
    let protocol: string;
    try {
      protocol = new URL(v).protocol;
    } catch {
      return httpsOnly ? "Use a full URL, starting https://." : "Use a full URL, starting https:// or http://.";
    }
    if (protocol === "https:") return null;
    if (httpsOnly) return "Use an https URL.";
    return protocol === "http:" ? null : "Use an https or http URL.";
  }
  return null;
}

export const keptFor = (days: number | null, plans: boolean) =>
  days === null ? null : `${plans ? "Your plan" : "This instance"} keeps ${days} ${days === 1 ? "day" : "days"}.`;

/** The days a retention setting really keeps under the plan's cap, when that's fewer than it says. */
export function cappedRetention(value: string, max: number | undefined): number | null {
  if (max === undefined || !/^\d+$/.test(value.trim())) return null;
  const days = Number(value);
  return days === 0 || days > max ? max : null;
}

/**
 * Where a value comes from is no longer shown (Trezy, Dec 3: no server-vs-
 * project-mode indicators), except a value the host sets, which can't be
 * changed here.
 */
export const SOURCES: Record<string, string> = { platform: "set by your host" };

type SettingRow = Omit<KnownSetting, "group"> & { setting?: InstanceSetting };

/** Settings in display order: known ones by group, held to the host's bounds, then any others the instance reports. */
export function arrangeSettings(list: InstanceSetting[], { settingBounds }: Pick<CorePolicy, "settingBounds"> = NO_POLICY): { group: string; rows: SettingRow[] }[] {
  const byKey = new Map(list.map((s) => [s.key, s]));
  const groups = new Map<string, SettingRow[]>();
  for (const { group, ...known } of KNOWN_SETTINGS) {
    const held = settingBounds[known.key];
    const row: SettingRow = { ...known, ...(held && { help: held.help, bounds: { min: held.min, max: held.max } }), setting: byKey.get(known.key) };
    groups.set(group, [...(groups.get(group) ?? []), row]);
  }
  const known = new Set(KNOWN_SETTINGS.map((k) => k.key));
  // Feature flags have their own tab, and hand-off settings their own section.
  const others = list.filter((s) => !known.has(s.key) && !LOGO_KEYS.has(s.key) && !s.key.startsWith("feature.") && !s.key.startsWith("space_handoff."));
  if (others.length > 0) groups.set("other", others.map((s) => ({ key: s.key, label: s.key, kind: "text" as const, setting: s })));
  return [...groups].map(([group, rows]) => ({ group, rows }));
}

/** A JSON array of plain values, as text; null for anything else. */
export function jsonList(value: string): string[] | null {
  if (!value.trim().startsWith("[")) return null;
  try {
    const parsed: unknown = JSON.parse(value);
    if (!Array.isArray(parsed) || !parsed.every((v) => ["string", "number", "boolean"].includes(typeof v))) return null;
    return parsed.map(String);
  } catch {
    return null;
  }
}
