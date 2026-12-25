import type { Job } from "../../data/types";
import { formatCount } from "../../format";

/** A job's status as a badge tone. */
export function statusTone(status: string): "neutral" | "accent" | "success" | "warning" | "danger" {
  switch (status) {
    case "running":
      return "accent";
    case "completed":
      return "success";
    case "failed":
      return "danger";
    case "paused":
    case "pausing":
    case "cancelling":
      return "warning";
    default:
      return "neutral";
  }
}

/** A job that may still change: polled, and offered pause, resume or cancel. */
export function isActive(job: Pick<Job, "status">): boolean {
  return ["pending", "running", "pausing", "paused", "cancelling"].includes(job.status);
}

/**
 * The progress a job reported, in a line: "812,004,221 of 1,292,879,745
 * (62%)" when it gives a count and a total, "1,637 processed" for a count
 * alone, or null when it reported nothing readable.
 */
export function progressLine(progress: unknown): string | null {
  if (!progress || typeof progress !== "object") return null;
  const p = progress as Record<string, unknown>;
  const done = typeof p.processed === "number" ? p.processed : typeof p.done === "number" ? p.done : null;
  const total = typeof p.total === "number" ? p.total : null;
  if (done !== null && total) {
    return `${formatCount(done)} of ${formatCount(total)} (${Math.floor((done / total) * 100)}%)`;
  }
  if (done !== null) return `${formatCount(done)} processed`;
  return null;
}

/** How long a job ran, or has been running: "4m 12s", "2h 3m". */
export function duration(job: Pick<Job, "startedAt" | "completedAt">, now: number = Date.now()): string | null {
  if (!job.startedAt) return null;
  const end = job.completedAt ? Date.parse(job.completedAt) : now;
  const seconds = Math.max(0, Math.round((end - Date.parse(job.startedAt)) / 1000));
  const h = Math.floor(seconds / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  const s = seconds % 60;
  if (h > 0) return `${h}h ${m}m`;
  if (m > 0) return `${m}m ${s}s`;
  return `${s}s`;
}

/** Backfills are jobs too; these are the ones with their own progress view. */
export function isBackfill(job: Pick<Job, "type">): boolean {
  return job.type === "happyview.backfill" || job.type === "backfill";
}

/**
 * A backfill its record source runs itself (a store pass, say: spaces-fix,
 * Dec 3), not HappyView's crawl or replay. It reads records against an
 * estimated total and fetches no repos, so completed means it read
 * everything; its failures, if any, are the source's to retry.
 */
export function runByExecutor(job: Pick<Job, "type" | "input">): boolean {
  if (!isBackfill(job)) return false;
  const source = (job.input as { source?: unknown } | null)?.source;
  return typeof source === "string" && !["auto", "crawl", "replay"].includes(source);
}

export type BackfillProgress = { unit: string; done: number; total: number; fraction: number; ratePerS: number | null; etaSeconds: number | null; estimate: boolean };

/** A backfill's progress, when it reports a count and a total. */
export function backfillProgress(job: Pick<Job, "progress" | "status"> & Partial<Pick<Job, "type" | "input">>): BackfillProgress | null {
  const p = (job.progress ?? {}) as Record<string, unknown>;
  const done = typeof p.processed === "number" ? p.processed : null;
  const total = typeof p.total === "number" ? p.total : null;
  if (done === null || !total) return null;
  const ratePerS = typeof p.rate_per_s === "number" ? p.rate_per_s : null;
  const running = job.status === "running";
  return {
    // What it counts, as the job says (hv#620: repos, records, blocks…); records when it doesn't.
    unit: typeof p.unit === "string" && p.unit ? p.unit : "records",
    done,
    total,
    // Against an estimate (hv#620, or a source's own pass before it says so), a running bar stops short of full (review, Dec 3).
    fraction: Math.min(
      (p.total_is_estimate === true || (job.type !== undefined && runByExecutor({ type: job.type, input: job.input }))) && job.status !== "completed" ? 0.99 : 1,
      done / total,
    ),
    ratePerS,
    etaSeconds: running && ratePerS ? Math.round((total - done) / ratePerS) : null,
    // hv#620: the source says its total is an estimate.
    estimate: p.total_is_estimate === true || (job.type !== undefined && runByExecutor({ type: job.type, input: job.input })),
  };
}

/**
 * What a backfill noted when it left its collections to their own backfills
 * (HappyView's `note`, e.g. "Each collection is backfilled by its own job."):
 * on a network-store tenant the store's executor backfills them, so an
 * account backfill skips its repos on purpose (ob-ops, Dec 3).
 */
export function jobNote(job: Pick<Job, "result" | "progress">): string | null {
  const from = (v: unknown) => (v && typeof v === "object" && typeof (v as { note?: unknown }).note === "string" ? ((v as { note: string }).note || null) : null);
  return from(job.result) ?? from(job.progress);
}

/**
 * How a job ended, for its badge (Trezy, Dec 3 round 2; ob-ops' cause the
 * same day). Failed only with an error. A backfill that left its repos to
 * the collections' own backfills (it says so in its note) is completed. One
 * that finished with repos it couldn't fetch, and no error, finished with
 * errors: its failures are counted on its page. A source's own pass against
 * an estimate is complete when it says so. One HappyView paused itself
 * says so.
 */
export function jobOutcome(job: Pick<Job, "status" | "progress" | "error"> & Partial<Pick<Job, "type" | "input" | "result">>): {
  label: string;
  tone: ReturnType<typeof statusTone>;
  /** Its repos were left to the collections' own backfills: nothing failed. */
  handedOff: boolean;
} {
  if (job.status === "completed" && job.error) return { label: "failed", tone: "danger", handedOff: false };
  // Only HappyView's own pause carries an error: work it couldn't finish.
  if (job.status === "paused" && job.error) return { label: "paused automatically", tone: "warning", handedOff: false };
  const p = job.status === "completed" ? backfillProgress(job) : null;
  const note = jobNote({ result: job.result ?? null, progress: job.progress });
  if (p && note && p.done < p.total) return { label: "completed", tone: statusTone("completed"), handedOff: true };
  if (p && !p.estimate && p.done < p.total) return { label: "finished with errors", tone: "warning", handedOff: false };
  return { label: job.status, tone: statusTone(job.status), handedOff: false };
}

/** Seconds as "3h 12m" or "45s". */
export function formatSeconds(seconds: number): string {
  const h = Math.floor(seconds / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  if (h > 0) return `${h}h ${m}m`;
  if (m > 0) return `${m}m ${seconds % 60}s`;
  return `${seconds}s`;
}
