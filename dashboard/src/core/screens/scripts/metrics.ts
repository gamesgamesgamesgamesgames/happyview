import type { MetricsStep, MetricsWindow, ScriptMetric, ScriptSeries } from "../../data/types";

export const WINDOWS: readonly MetricsWindow[] = ["1h", "24h", "7d", "30d"];

/** The step a window's chart is drawn at: the API's default for each. */
export const STEP_FOR: Record<MetricsWindow, MetricsStep> = { "1h": "1m", "24h": "30m", "7d": "1h", "30d": "1d" };

export const WINDOW_TEXT: Record<MetricsWindow, string> = { "1h": "the last hour", "24h": "the last 24 hours", "7d": "the last 7 days", "30d": "the last 30 days" };

const KIND_LABELS: Record<string, string> = { xrpc_query: "XRPC query", xrpc_procedure: "XRPC procedure", record_event: "Record hook", label: "Label hook", job: "Job" };

export function kindLabel(kind: string): string {
  return KIND_LABELS[kind] ?? kind.replace(/_/g, " ");
}

export function timeoutCount(outcomes: Record<string, number>): number {
  return outcomes.timeout ?? 0;
}

/** Runs that ended in anything but `ok` or a timeout, which counts apart. */
export function errorCount(outcomes: Record<string, number>): number {
  return Object.entries(outcomes).reduce((n, [outcome, count]) => (outcome === "ok" || outcome === "timeout" ? n : n + count), 0);
}

/** The failures in a set of outcomes, worst first: "3 runtime error, 1 timeout". */
export function failureBreakdown(outcomes: Record<string, number>): string {
  return Object.entries(outcomes)
    .filter(([outcome, n]) => outcome !== "ok" && n > 0)
    .sort((a, b) => b[1] - a[1])
    .map(([outcome, n]) => `${n.toLocaleString()} ${outcome.replace(/_/g, " ")}`)
    .join(", ");
}

/** Why a 7- or 30-day window shows less than it says; null when it doesn't. */
export function retentionNote(window: MetricsWindow, retentionDays: number | undefined): string | null {
  const days = window === "7d" ? 7 : window === "30d" ? 30 : 0;
  if (!retentionDays || days <= retentionDays) return null;
  return `Metrics are kept for ${retentionDays} ${retentionDays === 1 ? "day" : "days"}, so this shows ${retentionDays === 1 ? "one day" : `${retentionDays} days`}.`;
}

export type Segment = { key: string; label: string; side: "script" | "platform"; ms: number; share: number };

const STAGES: { key: keyof ScriptSeries["stages"]; label: string; side: Segment["side"] }[] = [
  { key: "prepare", label: "Prepare", side: "platform" },
  { key: "link", label: "Link", side: "platform" },
  { key: "allocate", label: "Allocate", side: "platform" },
  { key: "guest", label: "Script code", side: "script" },
  { key: "host", label: "Host calls", side: "script" },
  { key: "settle", label: "Settle", side: "platform" },
  { key: "teardown", label: "Teardown", side: "platform" },
];

/**
 * Where a mean run goes. The script's side is its own code and the host calls
 * it made; the rest is the platform building, linking, settling, and dropping
 * its instance. Each mean is over the runs that reached that stage, so the
 * parts sum close to, not exactly, the mean run time.
 */
export function runBreakdown(stages: ScriptSeries["stages"]): { segments: Segment[]; scriptShare: number | null } {
  const measured = STAGES.flatMap((s) => {
    const ms = stages[s.key];
    return ms !== null && ms > 0 ? [{ ...s, ms }] : [];
  });
  const total = measured.reduce((sum, s) => sum + s.ms, 0);
  const segments = measured.map((s) => ({ ...s, share: total > 0 ? s.ms / total : 0 }));
  const script = segments.filter((s) => s.side === "script").reduce((sum, s) => sum + s.ms, 0);
  return { segments, scriptShare: total > 0 ? script / total : null };
}

export function shareText(share: number): string {
  const pct = share * 100;
  return pct > 0 && pct < 1 ? "<1%" : `${Math.round(pct)}%`;
}

/** The performance table's columns, in order, with what each sorts by. A missing number sorts below every real one. */
export const METRIC_COLUMNS = [
  { key: "trigger", label: "script", numeric: false, value: (m: ScriptMetric) => m.trigger },
  { key: "kind", label: "kind", numeric: false, value: (m: ScriptMetric) => kindLabel(m.kind) },
  { key: "layer", label: "source", numeric: false, value: (m: ScriptMetric) => (m.layer === "project" ? "Project file" : "Dashboard") },
  { key: "runs", label: "runs", numeric: true, value: (m: ScriptMetric) => m.runs },
  { key: "p50", label: "p50", numeric: true, value: (m: ScriptMetric) => m.p50Ms },
  { key: "p95", label: "p95", numeric: true, value: (m: ScriptMetric) => m.p95Ms },
  { key: "max", label: "max", numeric: true, value: (m: ScriptMetric) => m.maxMs },
  { key: "errors", label: "errors", numeric: true, value: (m: ScriptMetric) => errorCount(m.outcomes) },
  { key: "timeouts", label: "timeouts", numeric: true, value: (m: ScriptMetric) => timeoutCount(m.outcomes) },
  { key: "memory", label: "memory peak", numeric: true, value: (m: ScriptMetric) => m.peakMemoryBytes },
  { key: "code", label: "code · host", numeric: true, value: (m: ScriptMetric) => m.guestMeanMs },
] as const satisfies readonly { key: string; label: string; numeric: boolean; value: (m: ScriptMetric) => string | number | null }[];

export type MetricSort = { key: (typeof METRIC_COLUMNS)[number]["key"]; desc: boolean };

/** Busiest first. */
export const DEFAULT_METRIC_SORT: MetricSort = { key: "runs", desc: true };

const compare = (a: string | number | null, b: string | number | null): number =>
  a === null || b === null ? (a === null ? (b === null ? 0 : -1) : 1) : typeof a === "string" || typeof b === "string" ? String(a).localeCompare(String(b)) : a - b;

export function sortMetrics(scripts: readonly ScriptMetric[], sort: MetricSort): ScriptMetric[] {
  const column = METRIC_COLUMNS.find((c) => c.key === sort.key)!;
  const sign = sort.desc ? -1 : 1;
  return [...scripts].sort((a, b) => sign * compare(column.value(a), column.value(b)));
}

/** A click on a column: the same one flips, another starts slowest or busiest first for numbers and from A for names. */
export function nextMetricSort(current: MetricSort, key: MetricSort["key"]): MetricSort {
  if (current.key === key) return { key, desc: !current.desc };
  return { key, desc: METRIC_COLUMNS.find((c) => c.key === key)!.numeric };
}
