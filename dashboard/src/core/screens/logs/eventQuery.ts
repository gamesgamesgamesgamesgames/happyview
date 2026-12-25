import type { EventQuery } from "../../data/types";

export const SEVERITIES = ["info", "warn", "error"] as const;
/** The event categories the admin API filters by prefix. */
export const CATEGORIES = ["lexicon", "record", "script", "backfill", "plugin", "space", "user", "api_client", "labeler", "linked_repo", "setting", "rate_limit", "admin"] as const;

export const CATEGORY_LABELS: Record<(typeof CATEGORIES)[number], string> = {
  lexicon: "lexicon",
  record: "record",
  script: "script",
  backfill: "backfill",
  plugin: "plugin",
  space: "space",
  user: "user",
  api_client: "API client",
  labeler: "labeler",
  linked_repo: "linked repo",
  setting: "setting",
  rate_limit: "rate limit",
  admin: "admin",
};
/** The quick time windows; "custom" takes dates. */
export const WINDOWS = [
  { id: "1h", label: "Last hour", ms: 3_600_000 },
  { id: "24h", label: "Last 24 hours", ms: 86_400_000 },
  { id: "7d", label: "Last 7 days", ms: 7 * 86_400_000 },
  { id: "30d", label: "Last 30 days", ms: 30 * 86_400_000 },
] as const;

/** The event log's filters as the URL keeps them, so a filtered view can be shared and survives a reload. */
export type EventFilters = {
  /** The subject contains this (HappyView matches `subject LIKE %q%`). */
  q: string;
  severity: string[];
  category: string[];
  /** A WINDOWS id, "custom" with `from`/`to` (YYYY-MM-DD, local), or "" for any time. */
  when: string;
  from: string;
  to: string;
};

export const NO_EVENT_FILTERS: EventFilters = { q: "", severity: [], category: [], when: "", from: "", to: "" };

/** A YYYY-MM-DD that is a real date, or "": a hand-edited URL mustn't reach `toISOString` (review, Dec 3). */
export function validDay(raw: string | null): string {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(raw ?? "");
  if (!m) return "";
  const d = new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3]));
  return d.getFullYear() === Number(m[1]) && d.getMonth() === Number(m[2]) - 1 && d.getDate() === Number(m[3]) ? raw! : "";
}

/** Local midnight at the start of `day`, `plus` days on: calendar days, so a daylight-saving day is 23 or 25 hours. */
const localDay = (day: string, plus = 0) => {
  const [y, m, d] = day.split("-").map(Number);
  return new Date(y!, m! - 1, d! + plus);
};

const list = (raw: string | null, allowed: readonly string[]) => (raw ?? "").split(",").filter((v) => allowed.includes(v));

export function readEventFilters(query: URLSearchParams): EventFilters {
  const when = query.get("when") ?? "";
  return {
    q: query.get("q") ?? "",
    severity: list(query.get("severity"), SEVERITIES),
    category: list(query.get("category"), CATEGORIES),
    when: when === "custom" || WINDOWS.some((w) => w.id === when) ? when : "",
    from: validDay(query.get("from")),
    to: validDay(query.get("to")),
  };
}

/** The filters written back over the page's other query parameters; empty ones are dropped. */
export function writeEventFilters(f: EventFilters, base = new URLSearchParams()): URLSearchParams {
  const out = new URLSearchParams(base);
  for (const key of ["q", "severity", "category", "when", "from", "to"]) out.delete(key);
  const q = f.q.trim();
  if (q) out.set("q", q);
  if (f.severity.length) out.set("severity", SEVERITIES.filter((s) => f.severity.includes(s)).join(","));
  if (f.category.length) out.set("category", CATEGORIES.filter((c) => f.category.includes(c)).join(","));
  if (f.when) out.set("when", f.when);
  if (f.when === "custom") {
    if (f.from) out.set("from", f.from);
    if (f.to) out.set("to", f.to);
  }
  return out;
}

/** How many filters are set (the search counts as one). */
export function activeEventFilters(f: EventFilters): number {
  return [f.q.trim(), f.severity.length, f.category.length, f.when === "custom" ? f.from || f.to : f.when].filter(Boolean).length;
}

/** A custom range the instance would refuse or that matches nothing. */
export function rangeProblem(f: EventFilters): string | undefined {
  if (f.when === "custom" && f.from && f.to && f.from > f.to) return "The start date is after the end date.";
  return undefined;
}

/**
 * The filters as /admin/events parameters. A window is measured back from
 * `now`; custom dates are whole days in the viewer's own time zone, the end
 * inclusive, so a shared link with dates means the same days, not the same
 * instants, to someone elsewhere.
 */
export function eventQuery(f: EventFilters, now: number): Omit<EventQuery, "cursor" | "limit"> {
  const out: Omit<EventQuery, "cursor" | "limit"> = {};
  const q = f.q.trim();
  if (q) out.subject = q;
  if (f.severity.length) out.severity = f.severity.join(",");
  if (f.category.length) out.category = f.category.join(",");
  const window = WINDOWS.find((w) => w.id === f.when);
  if (window) out.after = new Date(now - window.ms).toISOString();
  if (f.when === "custom") {
    if (validDay(f.from)) out.after = localDay(f.from).toISOString();
    if (validDay(f.to)) out.before = localDay(f.to, 1).toISOString();
  }
  return out;
}

export function severityTone(severity: string): "neutral" | "warning" | "danger" {
  return severity === "error" ? "danger" : severity === "warn" ? "warning" : "neutral";
}
