import type { Job, JobProgress } from "../../data/types";
import { formatCompact } from "../../format";

/** A job's progress as numbers: HappyView's summary, or what its raw progress says plainly. */
export function summaryOf(job: Pick<Job, "summary" | "progress">): JobProgress | null {
  if (job.summary) return job.summary;
  const p = (job.progress ?? {}) as Record<string, unknown>;
  const n = (v: unknown) => (typeof v === "number" && Number.isFinite(v) ? v : null);
  if (n(p.processed) === null && n(p.total) === null) return null;
  return {
    processed: n(p.processed),
    total: n(p.total),
    unit: typeof p.unit === "string" ? p.unit : "records",
    stage: typeof p.stage === "string" ? p.stage : null,
    recordsSeen: n(p.records),
    recordsWritten: null,
    ratePerS: n(p.rate_per_s),
    etaS: null,
  };
}

/** "scanning_repos" as "scanning repos". */
export const stageLabel = (stage: string) => stage.replace(/[_-]+/g, " ");

/** "seen 900K, 0 new": a backfill of a collection already held writes nothing new, and that isn't a failure. */
export function recordsLine(s: Pick<JobProgress, "recordsSeen" | "recordsWritten">): string | null {
  if (s.recordsSeen === null && s.recordsWritten === null) return null;
  const seen = s.recordsSeen === null ? null : `seen ${formatCompact(s.recordsSeen)}`;
  const written = s.recordsWritten === null ? null : `${formatCompact(s.recordsWritten)} new`;
  return [seen, written].filter(Boolean).join(", ");
}

export type ProgressPoint = { at: number; processed: number };

/** A rate per second; under one a second, with a decimal, so a slow job doesn't read as stopped (review, Dec 2). */
export function rateText(perS: number): string {
  // Rounded down, so 0.97 reads 0.9, not 1.0 (review, Dec 3).
  if (perS > 0 && perS < 1) return `${perS < 0.1 ? "<0.1" : (Math.floor(perS * 10) / 10).toFixed(1)}/s`;
  return `${formatCompact(Math.round(perS))}/s`;
}
