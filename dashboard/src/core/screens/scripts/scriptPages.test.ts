import { describe, expect, test } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { AdminApiError } from "../../data/api";
import { createFixtureAdapter, fixtureCodemod } from "../../data/fixtures";
import { createHappyViewAdapter, type AdminRequest } from "../../data/happyview";
import { scriptTarget } from "../../data/handlers";
import { noteAddedScript, returnLexicon, takeAddedScript } from "./added";
import { deleteEffect, familyOf, kindNote, migrationHint, scriptTitle } from "./rules";
import { errorCount, failureBreakdown, kindLabel, retentionNote, runBreakdown, shareText, timeoutCount } from "./metrics";
import { isStarter, starterFor, startersFrom } from "./starters";

const dir = join(import.meta.dir, "starters");
const files = Object.fromEntries(readdirSync(dir).flatMap((language) => readdirSync(join(dir, language)).map((file) => [`./starters/${language}/${file}`, readFileSync(join(dir, language, file), "utf8")])));

function recorder(answer: Record<string, unknown> = {}, status: Record<string, number> = {}) {
  const calls: { method: string; path: string; query?: string; json?: unknown }[] = [];
  const api = createHappyViewAdapter({
    send: async ({ method, path, query, json }: AdminRequest) => {
      calls.push({ method, path, query: query?.toString(), json });
      const key = `${method} ${path}`;
      const body = answer[key];
      return new Response(body === undefined ? null : JSON.stringify(body), { status: status[key] ?? (body === undefined ? 204 : 200) });
    },
    extrasTimeoutMs: 50,
  });
  return { api, calls };
}

describe("script starters", () => {
  const starters = startersFrom(files);

  test("each language has a job, record, and trigger starter; Lua's query and procedure files aren't form starters", () => {
    expect(Object.keys(starters).sort()).toEqual(["javascript", "lua", "typescript"]);
    for (const own of Object.values(starters)) expect(Object.keys(own).sort()).toEqual(["job", "recordEvent", "trigger"]);
  });

  test("a trigger picks the starter that matches how it reads the return value", () => {
    expect(starterFor(starters, "job.run", "lua")).toBe(files["./starters/lua/job.lua"]!);
    expect(starterFor(starters, "record.create", "typescript")).toBe(files["./starters/typescript/record-event.ts.txt"]!);
    expect(starterFor(starters, "xrpc.query", "javascript")).toBe(files["./starters/javascript/trigger.js.txt"]!);
    expect(starterFor(starters, "account:delete", "lua")).toBe(files["./starters/lua/trigger.lua"]!);
    expect(starterFor(starters, "xrpc.query", "python")).toBe("");
  });

  test("only an empty body or an untouched starter is replaced", () => {
    expect(isStarter(starters, "")).toBe(true);
    expect(isStarter(starters, starterFor(starters, "job.run", "typescript"))).toBe(true);
    expect(isStarter(starters, `${starterFor(starters, "job.run", "lua")}-- mine`)).toBe(false);
  });
});

describe("what a script id names", () => {
  test("labels on accounts are their own target", () => {
    const actor = scriptTarget("labeler.apply:_actor");
    expect(actor).toEqual({ kind: "actor" });
    expect(scriptTitle("labeler.apply:_actor", actor)).toStartWith("Accounts: ");
    expect(deleteEffect(actor)).toBe("Events stop running through it.");
  });

  test("families, and a malformed id has none", () => {
    expect(familyOf("record.create:a.b.c")).toBe("record");
    expect(familyOf("xrpc.query:a.b.c")).toBe("xrpc");
    expect(familyOf("labeler.apply:_actor")).toBe("labeler");
    expect(familyOf("job.run:export")).toBe("job");
    expect(familyOf("account:delete")).toBe("account");
    expect(familyOf("hook:p/h")).toBe("hook");
    expect(familyOf("nonsense")).toBeUndefined();
  });

  test("record scripts say how they fall back", () => {
    expect(kindNote(scriptTarget("record.index:a.b.c"))).toContain("no script of its own");
    expect(kindNote(scriptTarget("record.delete:a.b.c"))).toBe("Runs only when a record is deleted. Without it, record.index:a.b.c runs, if there is one.");
    expect(kindNote(scriptTarget("xrpc.query:a.b.c"))).toBeNull();
    expect(migrationHint(["unparseable"])).toBe("This script doesn't parse as Lua.");
    expect(migrationHint(["db", "now"])).toBe("Still reads db, now.");
  });

  test("the form returns only to an NSID", () => {
    expect(returnLexicon("?lexicon=com.example.post")).toBe("com.example.post");
    expect(returnLexicon("?lexicon=https://evil.example")).toBeNull();
    expect(returnLexicon("")).toBeNull();
  });

  test("a new record script's collection is remembered once", () => {
    const store = new Map<string, string>();
    const was = globalThis.sessionStorage;
    globalThis.sessionStorage = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => void store.set(k, v), removeItem: (k: string) => void store.delete(k) } as Storage;
    try {
      noteAddedScript("xrpc.query:a.b.c");
      expect(takeAddedScript()).toBeNull();
      noteAddedScript("record.create:a.b.c");
      expect(takeAddedScript()).toBe("a.b.c");
      expect(takeAddedScript()).toBeNull();
    } finally {
      globalThis.sessionStorage = was;
    }
  });
});

describe("migration, modules, and derelict hooks on the wire", () => {
  test("a script's v3 status, module, and history map across", async () => {
    const { api } = recorder({
      "GET /admin/scripts": [
        { id: "xrpc.query:a.b.c", script_type: "lua", description: null, updated_at: null, needs_migration: ["db"], recreatable: false, shadows_stored: true },
        { id: "xrpc.query:a.b.d", script_type: "rust", description: null, updated_at: null, layer: "project", locked: true, module: { module: "m", path: "modules/m", handler: "f", hash: "00" } },
      ],
    });
    const [old, built] = await api.listScripts();
    expect(old).toMatchObject({ needsMigration: ["db"], recreatable: false, shadowsStored: true, module: null });
    expect(built).toMatchObject({ needsMigration: [], recreatable: true, module: { module: "m", path: "modules/m", handler: "f", hash: "00" } });
  });

  test("the codemod's bodies: a preview, a draft, and an apply past markers", async () => {
    const { api, calls } = recorder({ "POST /admin/scripts/xrpc.query%3Aa.b.c/codemod": { source: "x", notes: [], changed: true } });
    await api.migrateScript("xrpc.query:a.b.c");
    await api.migrateScript("xrpc.query:a.b.c", { source: "db.query()" });
    await api.migrateScript("xrpc.query:a.b.c", { apply: true, allowMarkers: true });
    expect(calls.map((c) => c.json)).toEqual([{}, { source: "db.query()" }, { apply: true, allow_markers: true }]);
  });

  test("a refused save names the removed globals", async () => {
    const { api } = recorder({ "POST /admin/scripts": { error: "InvalidScript", message: "uses db", removed_globals: ["db"] } }, { "POST /admin/scripts": 400 });
    const refused = await api.saveScript({ id: "xrpc.query:a.b.c", language: "lua", body: "db.query()" }).catch((e: unknown) => e);
    expect(refused).toBeInstanceOf(AdminApiError);
    expect((refused as AdminApiError).removedGlobals).toEqual(["db"]);
  });

  test("derelict hooks, and none on a release without the route", async () => {
    const { api } = recorder({ "GET /admin/scripts/derelict-hooks": [{ trigger_id: "hook:p/h", plugin_id: "p", hook: "h", reason: "plugin_not_installed" }] });
    expect(await api.listDerelictHooks()).toEqual([{ triggerId: "hook:p/h", pluginId: "p", hook: "h", reason: "plugin_not_installed", path: undefined }]);
    expect(await recorder({}, { "GET /admin/scripts/derelict-hooks": 404 }).api.listDerelictHooks()).toEqual([]);
  });

  test("the fixtures: preview, refuse past markers, then apply with them", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const old = (await api.listScripts()).find((s) => s.needsMigration?.length)!;
    const preview = await api.migrateScript(old.id);
    expect(preview.changed).toBe(true);
    expect(preview.notes.length).toBe(1);
    await expect(api.migrateScript(old.id, { apply: true })).rejects.toThrow("markers");
    await api.migrateScript(old.id, { apply: true, allowMarkers: true });
    expect((await api.getScript(old.id)).needsMigration).toEqual(["now"]);
    await expect(api.saveScript({ id: "xrpc.query:a.b.x", language: "lua", body: "return db.query()" })).rejects.toMatchObject({ removedGlobals: ["db"] });
    expect(fixtureCodemod("local db = require('happyview.db')\nreturn db.x()").changed).toBe(false);
  });
});

describe("one script's runs", () => {
  test("timeouts count apart from errors", () => {
    const outcomes = { ok: 90, timeout: 2, runtime_error: 5, out_of_memory: 3 };
    expect(errorCount(outcomes)).toBe(8);
    expect(timeoutCount(outcomes)).toBe(2);
    expect(failureBreakdown(outcomes)).toBe("5 runtime error, 3 out of memory, 2 timeout");
    expect(kindLabel("record_event")).toBe("Record hook");
    expect(kindLabel("plugin_hook")).toBe("plugin hook");
  });

  test("a stored window says when retention cuts it short", () => {
    expect(retentionNote("30d", 7)).toBe("Metrics are kept for 7 days, so this shows 7 days.");
    expect(retentionNote("7d", 1)).toBe("Metrics are kept for 1 day, so this shows one day.");
    expect(retentionNote("7d", 30)).toBeNull();
    expect(retentionNote("30d", 0)).toBeNull();
    expect(retentionNote("24h", 1)).toBeNull();
  });

  test("the breakdown splits script from platform and skips what wasn't measured", () => {
    const { segments, scriptShare } = runBreakdown({ prepare: 1, link: null, allocate: 0, guest: 6, host: 2, settle: 1, teardown: null });
    expect(segments.map((s) => s.key)).toEqual(["prepare", "guest", "host", "settle"]);
    expect(scriptShare).toBe(0.8);
    expect(shareText(0.004)).toBe("<1%");
    expect(runBreakdown({ prepare: null, link: null, allocate: null, guest: null, host: null, settle: null, teardown: null }).scriptShare).toBeNull();
  });

  test("the series maps across, and a script with no runs is null", async () => {
    const { api, calls } = recorder({
      "GET /admin/metrics/scripts/xrpc.query%3Aa.b.c": {
        trigger: "xrpc.query:a.b.c",
        kind: "xrpc_query",
        layers: ["dashboard"],
        step: "1h",
        retention_days: 3,
        runs: 4,
        outcomes: { ok: 4 },
        wall_ms: { p50: 1, p95: 2, max: 3, mean: 1.5 },
        guest_ms: { p50: 1, p95: 1, p99: 1, max: 1, mean: 0.8 },
        host_ms_mean: 0.4,
        link_ms_mean: 0.1,
        memory_peak_bytes: { max: 2048, mean: 1024 },
        host_imports: [{ name: "happyview.db.query", calls: 8, ms_mean: 0.05 }],
        instructions_mean: null,
        points: [{ start: "2026-12-01T00:00:00Z", runs: 4, outcomes: { ok: 4 }, wall_ms: { p50: 1, p95: 2, max: 3 } }],
      },
    });
    const series = await api.getScriptSeries("xrpc.query:a.b.c", "7d", "1h");
    expect(calls[0]).toMatchObject({ path: "/admin/metrics/scripts/xrpc.query%3Aa.b.c", query: "window=7d&step=1h" });
    expect(series).toMatchObject({ retentionDays: 3, stages: { guest: 0.8, host: 0.4, link: 0.1, prepare: null }, hostImports: [{ name: "happyview.db.query", calls: 8, meanMs: 0.05 }], points: [{ runs: 4, p95Ms: 2 }] });
    expect(await recorder({}, { "GET /admin/metrics/scripts/x": 404 }).api.getScriptSeries("x", "1h", "1m")).toBeNull();
  });
});
