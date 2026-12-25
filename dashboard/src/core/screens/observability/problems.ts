import type { IngestMetric, ScriptMetric } from "../../data/types";
import { formatCount } from "../../format";
import { byCollection, failing, topBy } from "../analytics/analyticsFigures";

/** What the Pipeline tab reads into, in one shape, so the digest is testable without the instance. */
export type PipelineFacts = {
  /** Null when it couldn't be read, or the instance has script metrics off: then it says nothing, rather than "nothing failed". */
  ingest: IngestMetric[] | null;
  scripts: ScriptMetric[] | null;
  deadLetters: { count: number; more: boolean } | null;
  running: { count: number; more: boolean } | null;
  /** The instance has script metrics off: ingest and script failures can't be seen, so "nothing failing" can't be said. */
  metricsOff?: boolean;
  /** Ingest or script figures couldn't be read: nothing can be claimed about them either. */
  unread?: boolean;
};

/** The digest's lines: each a thing that's wrong now, worst first. Empty when nothing is. */
export function pipelineProblems(f: PipelineFacts): { key: string; kind: "ingest" | "script" | "dead-letters"; title: string; detail: string; nsid?: string }[] {
  const out: ReturnType<typeof pipelineProblems> = [];
  if (f.deadLetters && f.deadLetters.count > 0) {
    out.push({
      key: "dead-letters",
      kind: "dead-letters",
      title: `${formatCount(f.deadLetters.count)}${f.deadLetters.more ? "+" : ""} ${f.deadLetters.count === 1 && !f.deadLetters.more ? "record" : "records"} waiting in dead letters`,
      // Not only the last 24 hours: every one not yet retried or dismissed (review, Dec 3).
      detail: "A script failed on them, not only in the last 24 hours. Retry or dismiss each under Scripts › Dead Letters.",
    });
  }
  // Failed already counts the timed-out and dead-lettered records that failed: never added together (review, Dec 3).
  for (const c of failing(byCollection(f.ingest ?? [])).slice(0, 8)) {
    const among = [c.timeouts > 0 && `${formatCount(c.timeouts)} timed out`, c.deadLettered > 0 && `${formatCount(c.deadLettered)} dead-lettered`].filter(Boolean);
    out.push({
      key: `ingest:${c.collection}`,
      kind: "ingest",
      title: c.collection,
      detail: `${formatCount(c.failed)} of ${formatCount(c.records)} ingested failed in the last 24 hours${among.length ? ` (${among.join(", ")})` : ""}`,
      nsid: c.collection,
    });
  }
  for (const s of topBy(f.scripts ?? [], (r) => r.failures, (r) => r.trigger)) {
    out.push({ key: `script:${s.trigger}`, kind: "script", title: s.trigger, detail: `${formatCount(s.failures)} of ${formatCount(s.runs)} runs failed in the last 24 hours` });
  }
  return out;
}

/** What the tab leads with: the list, "Nothing failing", or neither when metrics are off and failures can't be seen. */
export function pipelineLead(f: PipelineFacts, problems: unknown[]): { metricsNote: boolean; ok: boolean } {
  return { metricsNote: Boolean(f.metricsOff), ok: problems.length === 0 && !f.metricsOff && !f.unread };
}
