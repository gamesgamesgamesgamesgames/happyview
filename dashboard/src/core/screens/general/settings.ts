import type { InstanceSetting } from "../../data/types";
import type { GeneralTab } from "../../routes";

export const GENERAL_TAB_LABELS: Record<GeneralTab, string> = {
  settings: "Instance Settings",
  "feature-flags": "Additional Features",
};

export type Kind = "text" | "url" | "number" | "boolean";
/** The whole numbers a number setting takes here, where narrower than HappyView's own. */
type Bounds = { min: number; max: number };

/** The settings HappyView documents, in the order they're shown, by group. `fallback` is the default when nothing is set. */
// Labels and help in Trezy's words (walk, Dec 3). A field with a default shows "default" until it's set.
export const KNOWN_SETTINGS: { group: string; key: string; label: string; kind: Kind; help?: string; fallback?: string; byDefault?: string; bounds?: Bounds }[] = [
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
  // HappyProto's DPA (Annex I): the customer keeps the event log for 24 hours to 30 days.
  { group: "logging", key: "event_log_retention_days", label: "Event log retention", kind: "number", help: "Days to keep entries, from 1 to 30. Default: 30.", byDefault: "30", bounds: { min: 1, max: 30 } },
];

/** The most days a retention setting takes (HappyView's MAX_RETENTION_DAYS: 100 years). */
const MAX_RETENTION_DAYS = 36_500;

/**
 * What's wrong with a value before it's sent, or null. The instance checks
 * retention and booleans itself, but not concurrency (0 stalls a backfill)
 * or URLs (a bad one goes into the OAuth client metadata).
 */
export function settingProblem(key: string, kind: Kind, value: string): string | null {
  const bounds = KNOWN_SETTINGS.find((k) => k.key === key)?.bounds;
  const v = value.trim();
  if (kind === "boolean") return v === "true" || v === "false" ? null : "Choose on or off.";
  if (!v) return "Give it a value, or use Reset.";
  if (kind === "number") {
    if (!/^\d+$/.test(v)) return "Use a whole number.";
    const n = Number(v);
    if (bounds) return n >= bounds.min && n <= bounds.max ? null : `Use ${bounds.min} to ${bounds.max}.`;
    if (key.endsWith("_days")) return n <= MAX_RETENTION_DAYS ? null : `Keep it to ${MAX_RETENTION_DAYS} days or fewer, or 0 to keep forever.`;
    return n >= 1 ? null : "Use 1 or more.";
  }
  if (kind === "url") {
    try {
      return new URL(v).protocol === "https:" ? null : "Use an https URL.";
    } catch {
      return "Use a full URL, starting https://.";
    }
  }
  return null;
}

export const keptFor = (days: number | null) => (days === null ? null : `Your plan keeps ${days} ${days === 1 ? "day" : "days"}.`);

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

/** Settings in display order: known ones by group, then any others the instance reports. */
export function arrangeSettings(
  list: InstanceSetting[],
): { group: string; rows: { key: string; label: string; kind: Kind; help?: string; fallback?: string; byDefault?: string; bounds?: Bounds; setting?: InstanceSetting }[] }[] {
  const byKey = new Map(list.map((s) => [s.key, s]));
  const groups = new Map<string, { key: string; label: string; kind: Kind; help?: string; fallback?: string; byDefault?: string; bounds?: Bounds; setting?: InstanceSetting }[]>();
  for (const known of KNOWN_SETTINGS) {
    groups.set(known.group, [...(groups.get(known.group) ?? []), { ...known, setting: byKey.get(known.key) }]);
  }
  const known = new Set(KNOWN_SETTINGS.map((k) => k.key));
  // Feature flags have their own tab, and hand-off settings their own section.
  const others = list.filter((s) => !known.has(s.key) && !s.key.startsWith("feature.") && !s.key.startsWith("space_handoff."));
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
