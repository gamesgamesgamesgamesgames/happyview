import { describe, expect, test } from "bun:test";
import { createFixtureAdapter } from "../data/fixtures";
import { resolveCoreRoute, corePaths } from "../routes";
import { coreNav } from "../shell/nav";
import { rateLimitLine } from "./apiClients/clientRules";
import { duration, isActive, progressLine, statusTone } from "./jobs/jobFormat";
import { severityTone } from "./logs/eventQuery";

const api = (mode?: "empty" | "error" | "forbidden") => createFixtureAdapter({ mode, latencyMs: 0 });

describe("jobs", () => {
  test("list newest first, page by cursor, filter by status", async () => {
    const a = api();
    const first = await a.listJobs({ limit: 10 });
    expect(first.jobs).toHaveLength(10);
    expect(first.jobs.some((j) => j.type === "happyview.backfill")).toBe(false);
    const second = await a.listJobs({ limit: 10, cursor: first.cursor });
    expect(new Set([...first.jobs, ...second.jobs].map((j) => j.id)).size).toBe(20);
    const failed = await a.listJobs({ status: "failed" });
    expect(failed.jobs.every((j) => j.status === "failed")).toBe(true);
    expect(failed.jobs.length).toBeGreaterThan(0);
  });

  test("pause, resume and cancel follow the job's state", async () => {
    const a = api();
    const jobs = [...(await a.listJobs({ limit: 25 })).jobs, ...(await a.listBackfills())];
    const running = jobs.find((j) => j.status === "running")!;
    const paused = jobs.find((j) => j.status === "paused")!;
    await a.pauseJob(running.id);
    expect((await a.getJob(running.id)).status).toBe("pausing");
    await a.resumeJob(paused.id);
    expect((await a.getJob(paused.id)).status).toBe("pending");
    await a.cancelJob(paused.id);
    expect((await a.getJob(paused.id)).status).toBe("cancelled");
    await expect(a.cancelJob(paused.id)).rejects.toMatchObject({ kind: "invalid" });
  });

  test("progress, duration, tone and activity read the job", () => {
    expect(progressLine({ processed: 50, total: 200 })).toBe("50 of 200 (25%)");
    expect(progressLine({ processed: 1500 })).toBe("1,500 processed");
    expect(progressLine({})).toBeNull();
    expect(duration({ startedAt: "2026-01-01T00:00:00Z", completedAt: "2026-01-01T02:03:00Z" })).toBe("2h 3m");
    expect(duration({ startedAt: null, completedAt: null })).toBeNull();
    expect(statusTone("failed")).toBe("danger");
    expect(statusTone("running")).toBe("accent");
    expect(isActive({ status: "paused" })).toBe(true);
    expect(isActive({ status: "completed" })).toBe(false);
  });
});

describe("logs", () => {
  test("filter by severity and category, page by cursor", async () => {
    const a = api();
    const errors = await a.listEvents({ severity: "error" });
    expect(errors.events.every((e) => e.severity === "error")).toBe(true);
    const scripts = await a.listEvents({ category: "script" });
    expect(scripts.events.every((e) => e.type.startsWith("script"))).toBe(true);
    const first = await a.listEvents({ limit: 50 });
    expect(first.cursor).toBe("50");
    expect(severityTone("warn")).toBe("warning");
  });
});

describe("API clients", () => {
  test("list, with the built-in hpy client marked", async () => {
    const clients = await api().listApiClients();
    expect(clients.find((c) => c.builtin)?.key).toBe("hvc_hpy");
    expect(rateLimitLine({ rateLimitCapacity: 500, rateLimitRefill: 10 })).toBe("500 tokens, 10/s");
    expect(rateLimitLine({ rateLimitCapacity: null, rateLimitRefill: null })).toBeNull();
  });
});

describe("every new page has its states", () => {
  test("empty, unreachable and refused", async () => {
    expect((await api("empty").listJobs()).jobs).toEqual([]);
    expect((await api("empty").listEvents()).events).toEqual([]);
    expect(await api("empty").listApiClients()).toEqual([]);
    await expect(api("error").listJobs()).rejects.toMatchObject({ kind: "network" });
    await expect(api("forbidden").listApiClients()).rejects.toMatchObject({ kind: "forbidden" });
  });

  test("routes and the sidebar", () => {
    expect(resolveCoreRoute(corePaths.jobs())).toEqual({ screen: "jobs" });
    expect(resolveCoreRoute(corePaths.job("abc"))).toEqual({ screen: "job", id: "abc" });
    // Trezy (Dec 3): Pipeline is the first tab; the event log has its own address.
    expect(resolveCoreRoute(corePaths.observability())).toEqual({ screen: "observability", tab: "pipeline" });
    expect(resolveCoreRoute(corePaths.observability("events"))).toEqual({ screen: "observability", tab: "events" });
    expect(resolveCoreRoute(corePaths.api("clients"))).toEqual({ screen: "api", tab: "clients" });
    const built = coreNav("/p", { overview: "/o" }).flatMap((g) => g.items.filter((i) => i.to).map((i) => i.title));
    expect(built).toEqual([
      "Overview",
      "Lexicons",
      "Spaces",
      "Scripts",
      "Jobs",
      "Lexicon Publishing",
      "API",
      "Labelers",
      "Plugins",
      "Service Identity",
      "Linked Repos",
      "Analytics",
      "Observability",
      "General",
      "Team",
    ]);
  });
});

describe("the rate-limit switch", () => {
  test("defaults on, turns off, and stays off", async () => {
    const a = api();
    const nsid = "games.gamesgamesgamesgames.listGames";
    expect((await a.getLexicon(nsid)).settings.rateLimited).toBe(true);
    await a.updateLexiconSettings(nsid, { rateLimited: false });
    expect((await a.getLexicon(nsid)).settings.rateLimited).toBe(false);
  });
});

describe("scripts and API sub-pages", () => {
  test("variables, dead letters, performance, keys and the proxy", async () => {
    const a = api();
    expect((await a.listScriptVariables()).map((v) => v.key)).toContain("MEILISEARCH_KEY");
    const open = await a.listDeadLetters({ status: "unresolved" });
    expect(open.deadLetters.every((d) => !d.resolvedAt)).toBe(true);
    await a.retryDeadLetter(open.deadLetters[0]!.id);
    expect((await a.listDeadLetters({ status: "unresolved" })).deadLetters).toHaveLength(open.deadLetters.length - 1);
    const { scripts: metrics } = await a.listScriptMetrics("24h");
    expect(metrics[0]!.runs).toBeGreaterThanOrEqual(metrics.at(-1)!.runs);
    expect((await a.listApiKeys()).some((k) => k.revokedAt)).toBe(true);
    expect((await a.getXrpcProxy()).mode).toBe("allowlist");
    expect(resolveCoreRoute(corePaths.scriptsTab("env"))).toEqual({ screen: "scripts", tab: "env" });
  });

  test("a backfill reports its own progress", async () => {
    const { backfillProgress, isBackfill } = await import("./jobs/jobFormat");
    const jobs = await api().listBackfills();
    expect(isBackfill(jobs[0]!)).toBe(true);
    const progress = backfillProgress(jobs[0]!)!;
    expect(progress.fraction).toBeGreaterThan(0.6);
    expect(progress.etaSeconds).toBeGreaterThan(0);
  });
});

describe("team, labelers, plugins and publishing rules", () => {
  test("list, with their states", async () => {
    const a = api();
    expect((await a.listTeam()).filter((m) => m.isSuper)).toHaveLength(1);
    expect((await a.listLabelers()).map((l) => l.status)).toContain("paused");
    expect((await a.listPlugins()).plugins.find((p) => p.id === "steam")?.secretsConfigured).toBe(false);
    expect((await a.listPublishingRules())[0]!.lexicons).toBeGreaterThan(0);
    expect(await api("empty").listTeam()).toEqual([]);
    await expect(api("forbidden").listPlugins()).rejects.toMatchObject({ kind: "forbidden" });
    for (const screen of ["team", "labelers", "plugins", "publishing"] as const) {
      expect(resolveCoreRoute(`/${screen}`)).toEqual({ screen });
    }
  });
});

describe("spaces, service identity and analytics", () => {
  test("read with their states", async () => {
    const a = api();
    const { spaces, cursor } = await a.listSpaces({ limit: 5 });
    expect(spaces).toHaveLength(5);
    expect(cursor).toBe("5");
    const detail = await a.getSpace(spaces[0]!.id);
    expect(detail.members.length).toBeGreaterThan(0);
    expect((await a.getServiceIdentity())?.mode).toBe("did_web");
    expect((await a.listServiceEntries()).map((e) => e.fragment)).toContain("#atproto_space_host");
    expect((await a.listVerificationMethods()).map((m) => m.fragment)).toEqual(["#attestation", "#atproto_space"]);
    const day = await a.listIngestMetrics("24h");
    const week = await a.listIngestMetrics("7d");
    expect(week.rows[0]!.records).toBeGreaterThan(day.rows[0]!.records);
    expect((await a.getTotals()).records).toBeGreaterThan(1_000_000_000);
    expect((await api("empty").listSpaces()).spaces).toEqual([]);
    await expect(api("error").getServiceIdentity()).rejects.toMatchObject({ kind: "network" });
    expect(resolveCoreRoute(corePaths.space("abc"))).toEqual({ screen: "space", id: "abc", tab: "overview" });
    expect(resolveCoreRoute(corePaths.space("abc", "identity"))).toEqual({ screen: "space", id: "abc", tab: "identity" });
    expect(resolveCoreRoute("/spaces/abc/overview")).toEqual({ screen: "not-found" });
  });
});

describe("edit flows", () => {
  test("script variables: set, refuse a bad key, delete", async () => {
    const a = api();
    await a.setScriptVariable("NEW_TOKEN", "s3cret");
    expect((await a.listScriptVariables()).map((v) => v.key)).toContain("NEW_TOKEN");
    // The value is never returned.
    expect(JSON.stringify(await a.listScriptVariables())).not.toContain("s3cret");
    await expect(a.setScriptVariable("bad key", "x")).rejects.toMatchObject({ kind: "invalid" });
    await a.deleteScriptVariable("NEW_TOKEN");
    expect((await a.listScriptVariables()).map((v) => v.key)).not.toContain("NEW_TOKEN");
  });

  test("API keys: the secret comes once, the list holds only the prefix; revoke", async () => {
    const a = api();
    const { key, secret } = await a.createApiKey("Deploy", ["lexicons:read"]);
    expect(secret.startsWith(key.prefix)).toBe(true);
    expect(JSON.stringify(await a.listApiKeys())).not.toContain(secret);
    await a.revokeApiKey(key.id);
    expect((await a.listApiKeys()).find((k) => k.id === key.id)?.revokedAt).not.toBeNull();
    await expect(a.createApiKey("", ["x"])).rejects.toMatchObject({ kind: "invalid" });
  });

  test("labelers: add, pause, resume, remove", async () => {
    const a = api();
    await a.addLabeler("did:plc:newlabeler");
    await a.setLabelerPaused("did:plc:newlabeler", true);
    expect((await a.listLabelers()).find((l) => l.did === "did:plc:newlabeler")?.status).toBe("paused");
    await a.setLabelerPaused("did:plc:newlabeler", false);
    await a.removeLabeler("did:plc:newlabeler");
    expect((await a.listLabelers()).some((l) => l.did === "did:plc:newlabeler")).toBe(false);
    await expect(a.addLabeler("not a did")).rejects.toMatchObject({ kind: "invalid" });
  });
});

describe("the sidebar marks the section on every tab", () => {
  test("API stays current on Keys", async () => {
    const { currentItem } = await import("../shell/nav");
    expect(currentItem(coreNav("/p", { overview: "/p" }), "/p/api/keys")).toBe("/p/api");
    expect(currentItem(coreNav("/p", { overview: "/p" }), "/p/scripts/env")).toBe("/p/scripts");
  });
});

describe("registry plugins (Trezy, Dec 2)", () => {
  test("an install starts on latest, else the first channel that installs", async () => {
    const { defaultChannel } = await import("./plugins/rules");
    const c = (installable: boolean) => ({ version: "1", state: "active" as const, installable });
    expect(defaultChannel({ channels: { latest: c(true), beta: c(true) } })).toBe("latest");
    expect(defaultChannel({ channels: { beta: c(true), alpha: c(true) } })).toBe("beta");
    expect(defaultChannel({ channels: { latest: c(false), alpha: c(true) } })).toBe("alpha");
    expect(defaultChannel({ channels: {} })).toBe("latest");
  });
});

describe("job progress as numbers (Trezy, Dec 2)", () => {
  test("HappyView's summary is typed; a raw backfill progress still reads", async () => {
    const { toJobProgress } = await import("../data/happyview");
    const { summaryOf, recordsLine, stageLabel } = await import("./jobs/stats");
    expect(toJobProgress({ processed: 4_140_000, total: 6_431_717, unit: "repos", stage: "scanning_repos", records_seen: 900_000, records_written: 0, rate_per_s: 41.5, eta_s: 120 })).toEqual({
      processed: 4_140_000,
      total: 6_431_717,
      unit: "repos",
      stage: "scanning_repos",
      recordsSeen: 900_000,
      recordsWritten: 0,
      ratePerS: 41.5,
      etaS: 120,
      totalIsEstimate: false,
    });
    expect(toJobProgress(null)).toBeNull();
    // An empty summary (a pending job) is none, so the raw progress shows (review, Dec 3).
    expect(toJobProgress({ total_is_estimate: false })).toBeNull();
    expect(summaryOf({ summary: undefined, progress: { processed: 5, total: 10, rate_per_s: 2 } })).toMatchObject({ processed: 5, total: 10, ratePerS: 2 });
    expect(summaryOf({ summary: undefined, progress: { lexicon: "x" } })).toBeNull();
    // An already-held collection: seen, nothing new, and not a failure.
    expect(recordsLine({ recordsSeen: 900_000, recordsWritten: 0 })).toBe("seen 900K, 0 new");
    expect(recordsLine({ recordsSeen: null, recordsWritten: null })).toBeNull();
    expect(stageLabel("scanning_repos")).toBe("scanning repos");
  });
});
