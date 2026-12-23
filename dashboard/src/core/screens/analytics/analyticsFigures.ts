import type { IngestMetric, MetricsWindow, Series, SeriesPoint } from "../../data/types";
import type { StackKey } from "../../ui/bars";
import type { SortField } from "@happyview/design-system/behaviors";

export const REQUEST_KINDS: StackKey[] = [
  { key: "query", label: "Queries", colour: 1 },
  { key: "procedure", label: "Procedures", colour: 4 },
  { key: "other", label: "Other", colour: 6 },
];
export const ORIGINS: StackKey[] = [
  { key: "live", label: "Live", colour: 1 },
  { key: "backfill", label: "Backfill", colour: 4 },
  { key: "store_pass", label: "Store pass", colour: 3 },
  { key: "retry", label: "Retry", colour: 6 },
  { key: "unknown", label: "Unknown", colour: 5 },
];

export const INGEST_SORTS: SortField<IngestMetric>[] = [
  { id: "records", label: "Records", get: (r) => r.records },
  { id: "collection", label: "Collection", get: (r) => r.collection },
  { id: "p95", label: "p95", get: (r) => r.p95Ms ?? undefined },
  { id: "failed", label: "Failed", get: (r) => r.failed },
];

export type RangeKey = "24h" | "7d" | "30d";
export const RANGES: { key: RangeKey; label: string; hours: number; window: MetricsWindow; chartStep: "1h" | "1d" }[] = [
  { key: "24h", label: "24 hours", hours: 24, window: "24h", chartStep: "1h" },
  { key: "7d", label: "7 days", hours: 24 * 7, window: "7d", chartStep: "1d" },
  { key: "30d", label: "30 days", hours: 24 * 30, window: "30d", chartStep: "1d" },
];

const HOUR = 3_600_000;

/**
 * The range and the one before it, the same length, ending at the current
 * hour's start. Counters are read by the hour either way (720 hours fits the
 * counter's 31-day limit), so the two totals cover equal time; the chart
 * sums hours into days for the longer ranges.
 */
export function rangeWindows(hours: number, now = Date.now()): { current: { from: string; to: string }; previous: { from: string; to: string } } {
  const end = Math.floor(now / HOUR) * HOUR;
  const iso = (t: number) => new Date(t).toISOString();
  return {
    current: { from: iso(end - hours * HOUR), to: iso(end) },
    previous: { from: iso(end - 2 * hours * HOUR), to: iso(end - hours * HOUR) },
  };
}

export const seriesTotal = (s?: Series | null) => (s ? s.points.reduce((n, p) => n + p.total, 0) : undefined);

/** Whole UTC days from hourly points, for the 7- and 30-day charts. */
export function byDay(points: SeriesPoint[]): SeriesPoint[] {
  const days = new Map<string, SeriesPoint>();
  for (const p of points) {
    const day = `${p.start.slice(0, 10)}T00:00:00.000Z`;
    const into = days.get(day) ?? { start: day, total: 0, by: {} };
    into.total += p.total;
    for (const [k, v] of Object.entries(p.by)) into.by[k] = (into.by[k] ?? 0) + v;
    days.set(day, into);
  }
  return [...days.values()].sort((a, b) => a.start.localeCompare(b.start));
}

/** HappyView keeps counter rows at least this long, whatever the event log's retention (counter.rs MIN_KEPT_DAYS). */
export const COUNTER_MIN_DAYS = 35;

/**
 * How long the counters reach back: the response's `retention_days` is the
 * event log's (0 keeps everything), and counters are kept at least
 * COUNTER_MIN_DAYS beside it (review, Dec 3).
 */
export const counterDays = (retentionDays?: number) => (retentionDays === undefined || retentionDays === 0 ? Infinity : Math.max(retentionDays, COUNTER_MIN_DAYS));

/**
 * The span the ingest figures really cover: unlike the counters, HappyView
 * sweeps ingest rows at the plan's retention itself, so on a short plan a
 * 30-day read is the last N days (review, Dec 3). Undefined when the range
 * is all kept.
 */
export function ingestDays(retentionDays: number | undefined, hours: number): number | undefined {
  if (retentionDays === undefined || retentionDays === 0) return undefined;
  return retentionDays * 24 < hours ? retentionDays : undefined;
}

/** Whether the range is all kept, and whether the range before it is too, so the two can be compared. */
export function coverage(retentionDays: number | undefined, hours: number): { shows: "all" | "part"; compares: boolean } {
  const kept = counterDays(retentionDays) * 24;
  return { shows: kept >= hours ? "all" : "part", compares: kept >= 2 * hours };
}

/**
 * Whether a window was counted from its start: a counter newer than the
 * window (an instance made since, or a release before the counter) has its
 * first point later, and a partial window is no baseline (review, Dec 3).
 * A window with no points at all is no baseline either.
 */
export function countedFromStart(s: Series | null | undefined, from: string, stepMs = HOUR): boolean {
  if (!s || s.points.length === 0) return false;
  const first = Math.min(...s.points.map((p) => Date.parse(p.start)));
  return first < Date.parse(from) + stepMs;
}

/** The whole UTC days a day chart shows: from the first full day in the range up to now, today the last and still under way. */
export function dayChartWindow(from: string, to: string): { from: string; to: string } {
  const DAY = 86_400_000;
  const start = Math.ceil(Date.parse(from) / DAY) * DAY;
  return { from: new Date(start).toISOString(), to };
}

/** The change in whole percent, 0 under 1%; undefined without a baseline. */
export function change(now: number | undefined, before: number | undefined): number | undefined {
  if (now === undefined || before === undefined || !(before > 0)) return undefined;
  const ratio = now / before - 1;
  return Math.abs(ratio) < 0.01 ? 0 : Math.round(ratio * 100);
}

/** "up 12% on the previous 7 days": neither good nor bad. */
export function versus(now: number | undefined, before: number | undefined, span: string): string | undefined {
  const pct = change(now, before);
  if (pct === undefined) return undefined;
  return pct === 0 ? `same as the previous ${span}` : `${pct > 0 ? "up" : "down"} ${Math.abs(pct)}% on the previous ${span}`;
}

/**
 * A collection's ingest. `failed` already counts the dead-lettered and timed-out
 * records that failed: they're flags on the same records, so they are never
 * added to it (review, Dec 3).
 */
export type CollectionIngest = { collection: string; records: number; failed: number; timeouts: number; deadLettered: number; p95Ms: number | null };

/** Failing collections, most failed first, timeouts breaking ties. */
export const failing = (rows: CollectionIngest[]) =>
  rows.filter((r) => r.failed > 0).sort((a, b) => b.failed - a.failed || b.timeouts - a.timeouts || a.collection.localeCompare(b.collection));

/** The ingest rows (one per collection and action) as one row per collection: counts summed, the slowest action's p95. */
export function byCollection(rows: IngestMetric[]): CollectionIngest[] {
  const out = new Map<string, CollectionIngest>();
  for (const r of rows) {
    const c = out.get(r.collection) ?? { collection: r.collection, records: 0, failed: 0, timeouts: 0, deadLettered: 0, p95Ms: null };
    c.records += r.records;
    c.failed += r.failed;
    c.timeouts += r.timeouts ?? 0;
    c.deadLettered += r.deadLettered ?? 0;
    if (r.p95Ms !== null && (c.p95Ms === null || r.p95Ms > c.p95Ms)) c.p95Ms = r.p95Ms;
    out.set(r.collection, c);
  }
  return [...out.values()];
}

/** The first `n` by a measure, largest first, ties by name; zero and missing values left out. */
export function topBy<T>(rows: T[], value: (r: T) => number | null | undefined, name: (r: T) => string, n = 8): T[] {
  return rows
    .filter((r) => (value(r) ?? 0) > 0)
    .sort((a, b) => (value(b) ?? 0) - (value(a) ?? 0) || name(a).localeCompare(name(b)))
    .slice(0, n);
}
