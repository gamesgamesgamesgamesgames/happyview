import type { CollectionSummary } from "../../data/api";
import type { BackfillInfo, HookStats, Job, JobSchedule, ReplayProgress } from "../../data/types";
import { formatCount } from "../../format";
import { formatSeconds } from "./jobFormat";

const SOURCE_LABELS: Record<string, string> = { auto: "Auto", replay: "Replay", crawl: "Crawl", "store-pass": "Network store" };

/** A backfill's source as its badge says it; an executor's own name reads as words. */
export function sourceLabel(source: string): string {
  const known = SOURCE_LABELS[source];
  if (known) return known;
  const words = source.replace(/[-_]+/g, " ").trim();
  return words.charAt(0).toUpperCase() + words.slice(1);
}

/** Which accounts a backfill covers: every one, the one DID it was given, or how many. */
export function accountsOf(b: Pick<BackfillInfo, "scope" | "did" | "totalRepos">): { did: string } | string {
  if (b.scope !== "dids") return "every account";
  if (b.did) return { did: b.did };
  const n = b.totalRepos ?? 0;
  return `${formatCount(n)} ${n === 1 ? "account" : "accounts"}`;
}

const LEGACY_NOTES: Record<string, string> = { "cancelled by user": "Cancelled by an operator" };

/** What a backfill that didn't fail says in its error, read as a note. Rows from before the wording changed keep the old text. */
export const errorNote = (error: string) => LEGACY_NOTES[error] ?? error;

const MOVING = ["running", "pausing", "cancelling"];
const FINISHED = ["completed", "cancelled", "failed"];

export const PHASES = ["discovering_repos", "resolving_pds", "fetching_records"] as const;
export type Phase = (typeof PHASES)[number];
export type PhaseState = "done" | "running" | "paused" | "stopped" | "waiting";

const REPLAY_STAGES = ["replaying", "replaying_accounts", "retrying_blocks"];

/** A replay reads the Jetstream archive: no accounts or data servers to list, a sequence range instead. */
export const isReplay = (b: Pick<BackfillInfo, "source" | "stage">) => b.source === "replay" || REPLAY_STAGES.includes(b.stage);

/** Whether a stage covers a phase: on the bounded queue, resolving and fetching run together, with discovery alongside until it's done. */
function covers(stage: string, phase: Phase, discovering: boolean): boolean {
  if (stage === "resolving_and_fetching") return phase !== "discovering_repos" || discovering;
  return stage === phase;
}

/**
 * Where a crawl stands in each of its phases: done, running, paused,
 * stopped there (failed or cancelled), or not reached yet.
 */
export function phaseStates(of: Pick<Job, "status"> & Partial<Pick<Job, "error">>, b: Pick<BackfillInfo, "stage" | "discoveryComplete">): Record<Phase, PhaseState> {
  // A completed backfill with an error failed (jobOutcome).
  const job = { status: of.status === "completed" && of.error ? "failed" : of.status };
  const discovering = !b.discoveryComplete;
  const at = b.stage === "resolving_and_fetching" || b.stage === "discovery_incomplete" ? 1 : PHASES.indexOf(b.stage as Phase);
  const reached = (phase: Phase) => job.status === "completed" || b.stage === "resolving_and_fetching" || at >= PHASES.indexOf(phase);
  const states = {} as Record<Phase, PhaseState>;
  for (const phase of PHASES) {
    const here = covers(b.stage, phase, discovering) || (phase === "discovering_repos" && discovering && MOVING.includes(job.status));
    if (MOVING.includes(job.status) && here) states[phase] = "running";
    else if ((job.status === "paused" || job.status === "pausing") && here) states[phase] = "paused";
    else if ((job.status === "failed" || job.status === "cancelled") && covers(b.stage, phase, discovering)) states[phase] = "stopped";
    else states[phase] = reached(phase) ? "done" : "waiting";
  }
  return states;
}

/** How far a replay's sweep has read through its sequence range, 0 to 1; null before it knows its tip. */
export function replayFraction({ afterSeq, throughSeq, tipSeq }: ReplayProgress): number | null {
  if (tipSeq === null || throughSeq === null || tipSeq <= afterSeq) return null;
  return Math.min(1, Math.max(0, (throughSeq - afterSeq) / (tipSeq - afterSeq)));
}

/** "2%", "0.4%", "<0.1%" of a 0-to-1 share. */
export function shareText(share: number): string {
  const percent = share * 100;
  if (percent >= 10) return `${Math.round(percent)}%`;
  if (percent >= 0.1) return `${percent.toFixed(1).replace(/\.0$/, "")}%`;
  return percent > 0 ? "<0.1%" : "0%";
}

/**
 * What a backfill's record scripts did, in reading order: the rate (the
 * average once it finished), the time left, and the failures. Dead-lettered
 * records and the scripts' share of the time come apart, for a link and a
 * line of their own.
 */
export function hookLine(stats: HookStats, finished: boolean): { parts: string[]; deadLettered: number; scriptShare: string | null } {
  const parts = [`${formatCount(stats.done)} records`];
  const rate = finished ? stats.avgRatePerS : stats.ratePerS;
  if (rate > 0) {
    const perSecond = rate >= 10 ? formatCount(Math.round(rate)) : rate.toFixed(1);
    parts.push(finished ? `averaged ${perSecond}/s` : `${perSecond}/s`);
  }
  if (!finished && stats.etaS !== null) parts.push(`about ${formatSeconds(Math.round(stats.etaS))} left`);
  if (stats.failed > 0) parts.push(`${formatCount(stats.failed)} failed${stats.timeouts > 0 ? ` (${formatCount(stats.timeouts)} timed out)` : ""}`);
  return { parts, deadLettered: stats.deadLettered, scriptShare: stats.scriptShare === null ? null : `${shareText(stats.scriptShare)} of the time in scripts` };
}

const SUMMARY_STATES: Record<NonNullable<CollectionSummary["state"]>, string> = {
  queued: "crawl queued",
  running: "crawling",
  complete: "crawl complete",
  failed: "crawl failed",
};

/** What an executor says about a collection beside its message: the records it holds, its crawl, and when it next tries. */
export function summaryParts(summary: Pick<CollectionSummary, "records" | "state" | "retryAt">, formatTime: (iso: string) => string, now = Date.now()): string[] {
  const parts: string[] = [];
  if (summary.records !== null) parts.push(`${formatCount(summary.records)} records`);
  if (summary.state) parts.push(SUMMARY_STATES[summary.state]);
  if (summary.retryAt) parts.push(Date.parse(summary.retryAt) <= now ? "next crawl attempt due" : `next crawl attempt at ${formatTime(summary.retryAt)}`);
  return parts;
}

/**
 * The collections a finished crawl stopped listing short of, with the
 * cursor to go on from, less those a later crawl of the network already
 * covers.
 */
export function continuable(job: Pick<Job, "status" | "createdAt">, b: Pick<BackfillInfo, "source" | "discoveryUnfinished">, others: Job[]): { collection: string; relayCursor: string }[] {
  if (job.status !== "completed" || b.source !== "crawl") return [];
  const covered = new Set(
    others
      .filter((o) => o.backfill?.source === "crawl" && o.backfill.scope === "network" && o.backfill.collection && o.createdAt > job.createdAt)
      .map((o) => o.backfill!.collection!),
  );
  return b.discoveryUnfinished.flatMap((d) => (d.relayCursor && !covered.has(d.collection) ? [{ collection: d.collection, relayCursor: d.relayCursor }] : []));
}

/** Whether a backfill's per-account detail may be cleared: a bounded one's queue is its work, so only once it's finished. */
export function clearable(job: Pick<Job, "status">, b: Pick<BackfillInfo, "recentCompletionsLimit">): boolean {
  if (MOVING.includes(job.status)) return false;
  return b.recentCompletionsLimit === null || FINISHED.includes(job.status);
}

/** Paused, or a replay that failed: it resumes from its saved sweeps. */
export const resumable = (job: Pick<Job, "status">, b: Pick<BackfillInfo, "source">) => job.status === "paused" || (job.status === "failed" && b.source === "replay");

/** The network store restarts a cancelled or failed store pass within about a minute, so it's paused, never cancelled. */
export const restartsUnlessPaused = (b: Pick<BackfillInfo, "source">) => b.source === "store-pass";

/** A schedule's cadence: its cron expression, or "every 6h". */
export function cadence(s: Pick<JobSchedule, "cron" | "intervalSecs">): string {
  if (s.cron) return s.cron;
  const secs = s.intervalSecs ?? 0;
  if (secs % 86_400 === 0) return `every ${secs / 86_400}d`;
  if (secs % 3_600 === 0) return `every ${secs / 3_600}h`;
  if (secs % 60 === 0) return `every ${secs / 60}m`;
  return `every ${secs}s`;
}

export const SCHEDULE_SOURCES: Record<JobSchedule["source"], string> = { admin: "admin", project: "happyview.toml", cache: "XRPC cache" };
