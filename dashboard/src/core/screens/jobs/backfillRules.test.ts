import { describe, expect, test } from "bun:test";
import type { BackfillInfo, HookStats, Job } from "../../data/types";
import { corePaths, resolveCoreRoute } from "../../routes";
import {
  accountsOf,
  cadence,
  clearable,
  continuable,
  errorNote,
  hookLine,
  isReplay,
  phaseStates,
  replayFraction,
  restartsUnlessPaused,
  resumable,
  sourceLabel,
  summaryParts,
} from "./backfillRules";
import { jobOutcome } from "./jobFormat";

const info = (over: Partial<BackfillInfo> = {}): BackfillInfo => ({
  collection: "com.example.post",
  did: null,
  scope: "network",
  source: "crawl",
  stage: "completed",
  totalRepos: null,
  resolvedRepos: null,
  processedRepos: null,
  totalRecords: null,
  discoveryComplete: true,
  discoveryUnfinished: [],
  recentCompletionsLimit: null,
  note: null,
  replay: null,
  hooks: null,
  rateLimited: 0,
  ...over,
});

const job = (over: Partial<Job> = {}): Job => ({
  id: "j1",
  type: "happyview.backfill",
  status: "completed",
  input: {},
  progress: {},
  result: null,
  error: null,
  createdBy: "",
  attempt: 1,
  createdAt: "2026-12-01T00:00:00Z",
  startedAt: null,
  completedAt: null,
  ...over,
});

const hooks = (over: Partial<HookStats> = {}): HookStats => ({ done: 1200, failed: 0, timeouts: 0, deadLettered: 0, ratePerS: 0, avgRatePerS: 0, etaS: null, scriptShare: null, ...over });

describe("a backfill's words", () => {
  test("sources read as words, an executor's name included", () => {
    expect(sourceLabel("crawl")).toBe("Crawl");
    expect(sourceLabel("store-pass")).toBe("Network store");
    expect(sourceLabel("my_executor")).toBe("My executor");
  });

  test("accounts: every one, the one DID, or how many", () => {
    expect(accountsOf(info())).toBe("every account");
    expect(accountsOf(info({ scope: "dids", did: "did:plc:x" }))).toEqual({ did: "did:plc:x" });
    expect(accountsOf(info({ scope: "dids", totalRepos: 1 }))).toBe("1 account");
    expect(accountsOf(info({ scope: "dids", totalRepos: 1200 }))).toBe("1,200 accounts");
  });

  test("an old cancel note reads as the new one", () => {
    expect(errorNote("cancelled by user")).toBe("Cancelled by an operator");
    expect(errorNote("something else")).toBe("something else");
  });

  test("HappyView's own pause carries its reason, and badges as paused automatically", () => {
    expect(jobOutcome(job({ status: "paused", error: "the relay kept failing" })).label).toBe("paused automatically");
    expect(jobOutcome(job({ status: "paused" })).label).toBe("paused");
  });
});

describe("a crawl's phases", () => {
  test("discovery alongside resolving and fetching, on the bounded queue", () => {
    expect(phaseStates({ status: "running" }, { stage: "resolving_and_fetching", discoveryComplete: false })).toEqual({
      discovering_repos: "running",
      resolving_pds: "running",
      fetching_records: "running",
    });
    expect(phaseStates({ status: "running" }, { stage: "resolving_and_fetching", discoveryComplete: true })).toEqual({
      discovering_repos: "done",
      resolving_pds: "running",
      fetching_records: "running",
    });
  });

  test("one phase at a time on the older queue, paused where it stopped", () => {
    expect(phaseStates({ status: "running" }, { stage: "resolving_pds", discoveryComplete: true })).toEqual({
      discovering_repos: "done",
      resolving_pds: "running",
      fetching_records: "waiting",
    });
    expect(phaseStates({ status: "paused" }, { stage: "fetching_records", discoveryComplete: true })).toEqual({
      discovering_repos: "done",
      resolving_pds: "done",
      fetching_records: "paused",
    });
  });

  test("a failed crawl stopped in the phase it failed in; a finished one is done throughout", () => {
    expect(phaseStates({ status: "completed" }, { stage: "discovering_repos", discoveryComplete: true })).toEqual({
      discovering_repos: "done",
      resolving_pds: "done",
      fetching_records: "done",
    });
    expect(phaseStates({ status: "failed" }, { stage: "discovering_repos", discoveryComplete: true })).toEqual({
      discovering_repos: "stopped",
      resolving_pds: "waiting",
      fetching_records: "waiting",
    });
    expect(phaseStates({ status: "completed", error: "the relay refused" }, { stage: "discovering_repos", discoveryComplete: true })).toEqual({
      discovering_repos: "stopped",
      resolving_pds: "waiting",
      fetching_records: "waiting",
    });
  });

  test("a replay reads the archive instead", () => {
    expect(isReplay(info({ source: "replay", stage: "pending" }))).toBe(true);
    expect(isReplay(info({ source: "auto", stage: "replaying_accounts" }))).toBe(true);
    expect(isReplay(info())).toBe(false);
    expect(replayFraction({ afterSeq: 100, throughSeq: 150, tipSeq: 200, bytes: 0, blocksFailed: 0 })).toBe(0.5);
    expect(replayFraction({ afterSeq: 0, throughSeq: null, tipSeq: null, bytes: 0, blocksFailed: 0 })).toBeNull();
  });
});

describe("a backfill's record scripts", () => {
  test("running: the rate now, the time left, and failures with timeouts", () => {
    expect(hookLine(hooks({ ratePerS: 41_822, etaS: 3_725, failed: 3, timeouts: 1, deadLettered: 2, scriptShare: 0.024 }), false)).toEqual({
      parts: ["1,200 records", "41,822/s", "about 1h 2m left", "3 failed (1 timed out)"],
      deadLettered: 2,
      scriptShare: "2.4% of the time in scripts",
    });
  });

  test("finished: the average, and no time left", () => {
    expect(hookLine(hooks({ ratePerS: 9, avgRatePerS: 4.25, etaS: 10 }), true).parts).toEqual(["1,200 records", "averaged 4.3/s"]);
  });
});

test("an executor's account of a collection: records, its crawl, and its next try", () => {
  const time = (iso: string) => `at ${iso}`;
  expect(summaryParts({ records: 1200, state: "running", retryAt: null }, time)).toEqual(["1,200 records", "crawling"]);
  expect(summaryParts({ records: null, state: "failed", retryAt: "2026-12-02T00:00:00Z" }, time, Date.parse("2026-12-01T00:00:00Z"))).toEqual([
    "crawl failed",
    "next crawl attempt at at 2026-12-02T00:00:00Z",
  ]);
  expect(summaryParts({ records: null, state: null, retryAt: "2026-12-01T00:00:00Z" }, time, Date.parse("2026-12-02T00:00:00Z"))).toEqual(["next crawl attempt due"]);
});

describe("what a finished backfill offers", () => {
  const stopped = info({ discoveryUnfinished: [{ collection: "com.example.post", relayCursor: "c1" }, { collection: "com.example.like", relayCursor: null }] });

  test("continue discovery: a finished crawl's collections with a cursor, less those a later crawl covers", () => {
    expect(continuable(job(), stopped, [])).toEqual([{ collection: "com.example.post", relayCursor: "c1" }]);
    expect(continuable(job({ status: "running" }), stopped, [])).toEqual([]);
    expect(continuable(job(), { ...stopped, source: "replay" }, [])).toEqual([]);
    const later = job({ id: "j2", createdAt: "2026-12-02T00:00:00Z", backfill: info() });
    const earlier = job({ id: "j0", createdAt: "2026-11-30T00:00:00Z", backfill: info() });
    expect(continuable(job(), stopped, [later])).toEqual([]);
    expect(continuable(job(), stopped, [earlier])).toEqual([{ collection: "com.example.post", relayCursor: "c1" }]);
  });

  test("clear details: never while it moves; a bounded one only once finished", () => {
    expect(clearable({ status: "running" }, info())).toBe(false);
    expect(clearable({ status: "paused" }, info())).toBe(true);
    expect(clearable({ status: "paused" }, info({ recentCompletionsLimit: 1000 }))).toBe(false);
    expect(clearable({ status: "completed" }, info({ recentCompletionsLimit: 1000 }))).toBe(true);
  });

  test("resume: paused, or a replay that failed; a store pass is paused, never cancelled", () => {
    expect(resumable({ status: "paused" }, info())).toBe(true);
    expect(resumable({ status: "failed" }, info({ source: "replay" }))).toBe(true);
    expect(resumable({ status: "failed" }, info())).toBe(false);
    expect(restartsUnlessPaused(info({ source: "store-pass" }))).toBe(true);
    expect(restartsUnlessPaused(info())).toBe(false);
  });
});

describe("job schedules", () => {
  test("a cadence: the cron expression, or the interval in its largest whole unit", () => {
    expect(cadence({ cron: "0 3 * * *", intervalSecs: null })).toBe("0 3 * * *");
    expect(cadence({ cron: null, intervalSecs: 172_800 })).toBe("every 2d");
    expect(cadence({ cron: null, intervalSecs: 7_200 })).toBe("every 2h");
    expect(cadence({ cron: null, intervalSecs: 300 })).toBe("every 5m");
    expect(cadence({ cron: null, intervalSecs: 90 })).toBe("every 90s");
  });

  test("schedules sit under Jobs; a job's UUID is never 'schedules'", () => {
    expect(resolveCoreRoute(corePaths.schedules())).toEqual({ screen: "schedules" });
    expect(resolveCoreRoute(corePaths.schedule("nightly-reconcile"))).toEqual({ screen: "schedule", id: "nightly-reconcile" });
    expect(resolveCoreRoute(corePaths.job("7c9e6679-7425-40de-944b-e07fc1f90ae7"))).toEqual({ screen: "job", id: "7c9e6679-7425-40de-944b-e07fc1f90ae7" });
    expect(resolveCoreRoute("/jobs/schedules/a/b")).toEqual({ screen: "not-found" });
  });
});
