import type { Child } from "../../dom/h";
import { splitList } from "../splitList";

/** Accounts typed one per line, or separated by commas or spaces. */
export function parseAccounts(text: string): string[] {
  return [...new Set(splitList(text).map((s) => s.replace(/^@/, "")).filter(Boolean))];
}

/** The one executor that backfills every chosen collection, or null when any is crawled (or unknown). */
export function storeOwned(executors: (string | null)[]): string | null {
  if (executors.length === 0 || executors.some((e) => e === null)) return null;
  const first = executors[0]!;
  return executors.every((e) => e === first) ? first : "Each collection's own backfill";
}

/** An executor as the sheet names it. */
export const ownerName = (executor: string) => (executor === "network-store" ? "The network store" : executor);

/**
 * What the start dialog says when `owner` already backfills the `chosen`
 * collections whole, and whether Start stays on: the records come from it,
 * with what it says it holds, unless the host refuses a backfill that would
 * fetch nothing itself.
 */
export function coveredBackfill(owner: string, chosen: Child, refuse: boolean, holds: string[] = []): { starts: boolean; words: Child[] } {
  const name = ownerName(owner);
  return refuse
    ? { starts: false, words: [`${name} already backfills `, chosen, " whole, so this backfill wouldn't fetch anything. Its own backfill jobs are in the list."] }
    : { starts: true, words: ["Records for ", chosen, ` come from ${name.replace(/^[A-Z]/, (c) => c.toLowerCase())}${holds.length ? `: ${holds.join(", ")}` : ""}.`] };
}

/** `work` over `items`, at most `size` at a time, the answers in order. */
export async function inBatches<T, R>(items: T[], size: number, work: (item: T) => Promise<R>): Promise<R[]> {
  const out: R[] = [];
  for (let i = 0; i < items.length; i += size) out.push(...(await Promise.all(items.slice(i, i + size).map(work))));
  return out;
}

/**
 * Who backfills a collection, asked once a minute at most per instance and
 * collection (review, Dec 3): reopening the sheet doesn't ask again, and a
 * plugin installed or removed is seen within the minute (re-check). A
 * failed ask isn't kept.
 */
const EXECUTOR_TTL_MS = 60_000;
const executorCache = new WeakMap<object, Map<string, { at: number; answer: Promise<string | null> }>>();
export function knownExecutor(api: { backfillExecutor(nsid: string): Promise<string | null> }, nsid: string, now = Date.now()): Promise<string | null> {
  let known = executorCache.get(api);
  if (!known) executorCache.set(api, (known = new Map()));
  const kept = known.get(nsid);
  if (kept && now - kept.at < EXECUTOR_TTL_MS) return kept.answer;
  const answer = api.backfillExecutor(nsid).catch(() => {
    known!.delete(nsid);
    return null;
  });
  known.set(nsid, { at: now, answer });
  return answer;
}

/** Forget who backfills what: a plugin installed, removed or changed may add or take away an executor (re-check, Dec 3). */
export function forgetExecutors(api: object) {
  executorCache.delete(api);
}
