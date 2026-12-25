import { describe, expect, test } from "bun:test";
import { createFixtureAdapter } from "../../data/fixtures";
import type { Job, JobProgress } from "../../data/types";
import { withDom } from "../../testing/dom";
import { retryPlan } from "./failures";
import { runByExecutor } from "./jobFormat";
import { backfillProgressView, jobStats } from "./progress";

withDom();

const stats = (job: Parameters<typeof jobStats>[0], summary: JobProgress) => jobStats(job, summary, []).outerHTML;
const rowProgress = (job: Job) => backfillProgressView(job)?.outerHTML ?? "";

const backfill = (source: string, status = "completed") => ({ status, type: "happyview.backfill", input: { source } });
const crawl: JobProgress = { processed: 9_610, total: 10_000, unit: "repos", stage: "completed", recordsSeen: 88_410, recordsWritten: null, ratePerS: null, etaS: null };
const pass: JobProgress = { processed: 6_039_999, total: 6_431_717, unit: "records", stage: "completed", recordsSeen: null, recordsWritten: null, ratePerS: null, etaS: null };

describe("finished backfills (Trezy's walk and spaces-fix, Dec 3)", () => {
  test("a store pass reads records against an estimate: completed is complete, with no split or failures", () => {
    expect(runByExecutor(backfill("store-pass"))).toBe(true);
    expect(runByExecutor(backfill("crawl"))).toBe(false);
    expect(runByExecutor({ type: "happyview.backfill", input: {} })).toBe(false);
    const html = stats(backfill("store-pass"), pass);
    expect(html).toContain("6,039,999 records (about 6,431,717 estimated)");
    expect(html).not.toContain("couldn't");
    expect(html).not.toContain("94%");
  });

  test("a crawl that gave up on some repos says how many were fetched and how many couldn't be", () => {
    const html = stats(backfill("crawl"), crawl);
    expect(html).toContain("9,610 fetched · 390 couldn't be fetched");
    expect(html).not.toContain("time left");
  });

  test("a running one still shows its share", () => {
    expect(stats(backfill("crawl", "running"), crawl)).toContain("96%");
  });

  test("the list rows say the same", () => {
    const row = (source: string, unit: string) => ({ ...backfill(source), progress: { processed: 9_610, total: 10_000, unit } }) as unknown as Job;
    expect(rowProgress(row("crawl", "repos"))).toContain("390 couldn't be fetched");
    expect(rowProgress(row("store-pass", "records"))).toContain("9,610 records (about 10,000 estimated)");
  });

  test("a retry takes the retryable kinds only; a store pass has none to show", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const failures = await api.backfillFailures("c0a1f2e3-5b6d-4e7f-8a9b-0c1d2e3f4a5b");
    const plan = retryPlan(failures);
    expect(plan.kinds).toEqual(["timeout"]);
    expect([plan.noun, plan.words, plan.left]).toEqual(["repos", "234 timeouts", "117 deactivated accounts and 39 DID documents not found"]);
    expect(retryPlan({ counts: [{ kind: "replay_block", count: 3, retryable: true }] }).noun).toBe("blocks");
    expect(failures.counts.reduce((n, c) => n + c.count, 0)).toBe(390);
    expect((await api.backfillFailures("5df1b3f6-ebe1-4ad6-9e74-46e2113cc32f")).counts).toEqual([]);
  });
});

describe("hv#620: a total the job marks as an estimate", () => {
  test("completed reads as complete; running shows ~ before the total", () => {
    const est: JobProgress = { ...pass, totalIsEstimate: true };
    const done = stats(backfill("crawl"), est);
    expect(done).toContain("6,039,999 records (about 6,431,717 estimated)");
    const running = stats(backfill("crawl", "running"), est);
    expect(running).toContain("6,039,999 of ~6,431,717 records");
  });
});

test("a running job past its estimate stops short of a full bar", () => {
  const over: JobProgress = { processed: 7_000_000, total: 6_431_717, unit: "records", stage: null, recordsSeen: null, recordsWritten: null, ratePerS: null, etaS: null, totalIsEstimate: true };
  const html = stats(backfill("crawl", "running"), over);
  expect(html).toContain("width: 99%");
});

test("a running store pass before hv#620 stops short of full in its list row too", () => {
  const job = { status: "running", type: "happyview.backfill", input: { source: "store-pass" }, progress: { processed: 7_000, total: 6_000, unit: "records" } } as unknown as Job;
  expect(rowProgress(job)).toContain("width: 99%");
});

test("backfillProgress itself caps a running store pass before hv#620, as JobStats does", async () => {
  const { backfillProgress } = await import("./jobFormat");
  const p = backfillProgress({ status: "running", type: "happyview.backfill", input: { source: "store-pass" }, progress: { processed: 7_000, total: 6_000, unit: "records" } } as never);
  expect(p?.fraction).toBe(0.99);
  expect(p?.estimate).toBe(true);
  expect(backfillProgress({ status: "running", type: "happyview.backfill", input: { source: "crawl" }, progress: { processed: 3_000, total: 6_000 } } as never)?.fraction).toBe(0.5);
});

test("failed only with an error; repos left to the store's backfill are completed, with its note (ob-ops, Dec 3)", async () => {
  const { jobOutcome, jobNote } = await import("./jobFormat");
  const job = (processed: number, total: number, extra: object = {}) =>
    ({ status: "completed", type: "happyview.backfill", input: { source: "auto" }, progress: { processed, total, unit: "repos" }, error: null, result: null, ...extra }) as never;
  const handed = job(0, 1, { result: { note: "Each collection is backfilled by its own job." } });
  expect(jobOutcome(handed)).toEqual({ label: "completed", tone: "success", handedOff: true });
  expect(jobNote(handed)).toBe("Each collection is backfilled by its own job.");
  expect(jobOutcome(job(0, 1, { error: "No collections to backfill." }))).toEqual({ label: "failed", tone: "danger", handedOff: false });
  expect(jobOutcome(job(3, 5)).label).toBe("finished with errors");
  expect(jobOutcome(job(5, 5)).label).toBe("completed");
  // A store pass reads against an estimate: completed is complete.
  expect(jobOutcome(job(0, 6000, { input: { source: "store-pass" } })).label).toBe("completed");
});

test("the start sheet knows when the store backfills every chosen collection (ob-ops, Dec 3)", async () => {
  const { storeOwned, ownerName } = await import("./backfill");
  expect(storeOwned(["network-store"])).toBe("network-store");
  expect(storeOwned(["network-store", null])).toBeNull();
  expect(storeOwned([])).toBeNull();
  expect(storeOwned(["network-store", "other"])).toBe("Each collection's own backfill");
  expect(ownerName("network-store")).toBe("The network store");
});

test("a covered backfill starts with its records from the store, unless the host refuses it (parity audit, Dec 23)", async () => {
  const { coveredBackfill } = await import("./backfill");
  expect(coveredBackfill("network-store", "every collection here", false)).toEqual({ starts: true, words: ["Records for ", "every collection here", " come from the network store."] });
  const refused = coveredBackfill("network-store", "a.b.c", true);
  expect(refused.starts).toBe(false);
  expect(refused.words.join("")).toBe("The network store already backfills a.b.c whole, so this backfill wouldn't fetch anything. Its own backfill jobs are in the list.");
  expect(coveredBackfill("Each collection's own backfill", "these", false).words.at(-1)).toBe(" come from each collection's own backfill.");
});

test("the executor check runs a few at a time, answers in order (review, Dec 3)", async () => {
  const { inBatches } = await import("./backfill");
  let live = 0;
  let most = 0;
  const out = await inBatches([1, 2, 3, 4, 5, 6, 7, 8, 9], 4, async (n) => {
    live++;
    most = Math.max(most, live);
    await new Promise((r) => setTimeout(r, 1));
    live--;
    return n * 2;
  });
  expect(out).toEqual([2, 4, 6, 8, 10, 12, 14, 16, 18]);
  expect(most).toBeLessThanOrEqual(4);
});

test("who backfills a collection is kept for a minute, then asked again (re-check, Dec 3)", async () => {
  const { knownExecutor } = await import("./backfill");
  let asked = 0;
  const api = { backfillExecutor: async () => (asked++, "network-store") };
  await knownExecutor(api, "a.b.c", 0);
  await knownExecutor(api, "a.b.c", 30_000);
  expect(asked).toBe(1);
  await knownExecutor(api, "a.b.c", 61_000);
  expect(asked).toBe(2);
});

test("a plugin change forgets who backfills what (re-check, Dec 3)", async () => {
  const { knownExecutor, forgetExecutors } = await import("./backfill");
  let asked = 0;
  const api = { backfillExecutor: async () => (asked++, "network-store") };
  await knownExecutor(api, "a.b.c", 0);
  forgetExecutors(api);
  await knownExecutor(api, "a.b.c", 1_000);
  expect(asked).toBe(2);
});
