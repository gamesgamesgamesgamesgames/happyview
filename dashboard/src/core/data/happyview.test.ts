import { describe, expect, test } from "bun:test";
import { AdminApiError } from "./api";
import { createHappyViewAdapter, instant, type AdminRequest } from "./happyview";
import { isLocked } from "./types";

type Call = { method: string; url: string; body?: unknown; cache?: RequestCache };

/** A fake instance: answers by "METHOD path", and records every call. */
function fakeInstance(routes: Record<string, { status?: number; body?: unknown } | (() => never)>) {
  const calls: Call[] = [];
  const send = async ({ method, path, query, json, cache }: AdminRequest) => {
    const url = query && query.toString() ? `${path}?${query}` : path;
    calls.push({ method, url, body: json, ...(cache ? { cache } : {}) });
    const route = routes[`${method} ${url}`] ?? routes[`${method} ${path}`];
    if (typeof route === "function") return route();
    if (!route) return new Response(JSON.stringify({ error: "not found" }), { status: 404 });
    const status = route.status ?? 200;
    return new Response(status === 204 ? null : JSON.stringify(route.body ?? null), { status });
  };
  return { calls, api: createHappyViewAdapter({ send, defaultTokenCost: 3, extrasTimeoutMs: 50 }) };
}

const at0 = "2026-11-29T00:00:00Z";

const LEXICONS = [
  { id: "com.example.post", revision: 2, lexicon_type: "record", layer: "manual", path: null, created_at: "2026-01-01T00:00:00Z", updated_at: "2026-01-02T00:00:00Z" },
  { id: "com.example.getPost", revision: 1, lexicon_type: "query", layer: "project", path: "src/lexicons/getPost.json", created_at: null, updated_at: null },
];

describe("the HappyView adapter", () => {
  test("joins lexicons with counts, handlers, publishing and DNS", async () => {
    const { api } = fakeInstance({
      "GET /admin/lexicons": { body: LEXICONS },
      "GET /admin/scripts": { body: [{ id: "record.create:com.example.post", script_type: "lua", description: null, updated_at: null }] },
      "GET /admin/stats": { body: { total_records: 42, collections: [{ collection: "com.example.post", count: 42 }] } },
      "GET /admin/lexicon-publishing": {
        body: {
          lexicons: [
            {
              nsid: "com.example.post",
              rule_id: "r1",
              rule_pattern: "com.example.*",
              auto_publish: true,
              target: { did: "did:plc:pub", handle: "pub.example" },
              status: "current",
              publication: { published_at: "2026-01-03T00:00:00Z" },
            },
          ],
        },
      },
      "GET /admin/lexicon-publishing/dns": { body: [{ authority: "example.com", did: "did:plc:pub", error: null }] },
    });
    const [post, getPost] = await api.listLexicons();
    expect(post).toMatchObject({
      nsid: "com.example.post",
      type: "record",
      recordCount: 42,
      handlers: { set: 1, total: 5 },
      authority: { domain: "example.com", did: "did:plc:pub" },
      publication: { status: "current", publishedAt: "2026-01-03T00:00:00Z", rulePattern: "com.example.*" },
    });
    expect(getPost).toMatchObject({ type: "query", source: "project", path: "src/lexicons/getPost.json", recordCount: undefined });
  });

  test("goes on without reads the caller isn't permitted", async () => {
    const { api } = fakeInstance({
      "GET /admin/lexicons": { body: LEXICONS },
      "GET /admin/scripts": { status: 403, body: { error: "forbidden" } },
      "GET /admin/stats": { status: 403, body: { error: "forbidden" } },
      "GET /admin/lexicon-publishing": { status: 403, body: { error: "forbidden" } },
      "GET /admin/lexicon-publishing/dns": { status: 403, body: { error: "forbidden" } },
    });
    const list = await api.listLexicons();
    expect(list).toHaveLength(2);
    expect(list[0]!.publication).toBeUndefined();
  });

  test("maps refusals to the screens' states", async () => {
    const forbidden = fakeInstance({ "GET /admin/scripts": { status: 403, body: { error: "not an admin" } } });
    const error = await forbidden.api.listScripts().catch((e: unknown) => e);
    expect(error).toBeInstanceOf(AdminApiError);
    expect((error as AdminApiError).kind).toBe("forbidden");
    expect((error as AdminApiError).message).toBe("not an admin");

    const signedOut = fakeInstance({ "GET /admin/lexicons": { status: 401, body: { error: "expired" } } });
    await expect(signedOut.api.listLexicons()).rejects.toMatchObject({ kind: "unauthorized" });
  });

  test("an unreachable instance is a network error", async () => {
    const { api } = fakeInstance({
      "GET /admin/lexicons": () => {
        throw new TypeError("fetch failed");
      },
    });
    await expect(api.listLexicons()).rejects.toMatchObject({ kind: "network" });
  });

  test("a refused upload carries the instance's issues", async () => {
    const issues = [{ path: "defs.main.key", message: "unknown record key", severity: "error" }];
    const { api } = fakeInstance({ "POST /admin/lexicons": { status: 400, body: { error: "not valid", issues } } });
    const error = (await api.saveLexicon({}).catch((e: unknown) => e)) as AdminApiError;
    expect(error.kind).toBe("invalid");
    expect(error.issues).toEqual(issues as never);
  });

  test("records map from the wire, page by cursor, and can be read back", async () => {
    const { api, calls } = fakeInstance({
      "GET /admin/records": {
        body: {
          records: [
            {
              uri: "at://did:plc:a/com.example.post/3k",
              did: "did:plc:a",
              collection: "com.example.post",
              rkey: "3k",
              cid: "bafy",
              indexed_at: "2026-01-01T00:00:00Z",
              record: { text: "hi", createdAt: "2025-12-31T00:00:00Z" },
              labels: [{ val: "!warn" }],
            },
          ],
          cursor: "20",
        },
      },
    });
    const page = await api.listRecords("com.example.post", { cursor: "abc", limit: 25 });
    expect(calls[0]!.url).toBe("/admin/records?collection=com.example.post&limit=25&cursor=abc");
    expect(page.cursor).toBe("20");
    expect(page.records[0]).toMatchObject({ rkey: "3k", createdAt: "2025-12-31T00:00:00Z", labels: [{ value: "!warn", source: null }] });
    expect(await api.getRecord("at://did:plc:a/com.example.post/3k")).toMatchObject({ cid: "bafy" });
    await expect(api.getRecord("at://did:plc:b/com.example.post/x")).rejects.toMatchObject({ kind: "not-found" });
  });

  test("removing a service unbinds the lexicon rather than deleting the service", async () => {
    const { api, calls } = fakeInstance({ "DELETE /admin/service-entries/7/xrpcs": { status: 204 } });
    await api.removeLexiconFromService("com.example.getPost", "7");
    expect(calls[0]).toEqual({ method: "DELETE", url: "/admin/service-entries/7/xrpcs", body: { lexicon_ids: ["com.example.getPost"] } });
  });

  test("auto-publish changes the matching rule", async () => {
    const { api, calls } = fakeInstance({
      "GET /admin/lexicon-publishing": { body: { lexicons: [{ nsid: "com.example.post", rule_id: "r1" }] } },
      "PATCH /admin/lexicon-publishing/rules/r1": { body: {} },
    });
    await api.updateLexiconSettings("com.example.post", { autoPublish: false });
    expect(calls.at(-1)).toEqual({ method: "PATCH", url: "/admin/lexicon-publishing/rules/r1", body: { auto_publish: false } });
  });

  test("script stats come from the 24-hour metrics window", async () => {
    const { api } = fakeInstance({
      "GET /admin/scripts": { body: [{ id: "xrpc.query:com.example.getPost", script_type: "lua", description: "x", updated_at: null }] },
      "GET /admin/metrics/scripts?window=24h": {
        body: {
          scripts: [
            { trigger: "xrpc.query:com.example.getPost", runs: 4, outcomes: { ok: 3, runtime: 1 }, wall_ms: { mean: 2 }, memory_peak_bytes: { max: 2048 } },
          ],
        },
      },
    });
    const [script] = await api.listScripts();
    expect(script!.stats).toEqual({ window: "24h", runs: 4, meanMs: 2, peakMemoryBytes: 2048, failures: 1 });
  });

  test("publishing reports a per-lexicon failure", async () => {
    const { api } = fakeInstance({
      "POST /admin/lexicon-publishing/publish": { body: { results: [{ nsid: "com.example.post", ok: false, error: "no rule" }] } },
    });
    expect(await api.publishLexicon("com.example.post")).toEqual({ ok: false, error: "no rule" });
  });

  test("saving keeps the stored token cost and backfill, which the upsert would reset", async () => {
    const { api, calls } = fakeInstance({
      "GET /admin/lexicons/com.example.getPost": {
        body: { id: "com.example.getPost", revision: 1, lexicon_type: "query", token_cost: 7, backfill: true, layer: "manual" },
      },
      "POST /admin/lexicons": { body: { id: "com.example.getPost", revision: 2 } },
    });
    await api.saveLexicon({ lexicon: 1, id: "com.example.getPost", defs: {} });
    expect(calls.at(-1)!.body).toEqual({ lexicon_json: { lexicon: 1, id: "com.example.getPost", defs: {} }, backfill: true, token_cost: 7 });
  });

  test("adding a lexicon that exists is refused, not an overwrite", async () => {
    const { api, calls } = fakeInstance({
      "GET /admin/lexicons/com.example.post": { body: LEXICONS[0] },
    });
    await expect(api.saveLexicon({ id: "com.example.post" }, { create: true })).rejects.toMatchObject({ kind: "invalid" });
    expect(calls.some((c) => c.method === "POST")).toBe(false);
  });

  test("a network lexicon is stopped on its own route", async () => {
    const { api, calls } = fakeInstance({ "DELETE /admin/network-lexicons/app.bsky.actor.profile": { status: 204 } });
    await api.deleteLexicon("app.bsky.actor.profile", "network");
    expect(calls[0]!.url).toBe("/admin/network-lexicons/app.bsky.actor.profile");
  });

  test("settings of a network or project lexicon are refused before anything is sent", async () => {
    const { api, calls } = fakeInstance({
      "GET /admin/lexicons/com.example.getPost": { body: { ...LEXICONS[1], token_cost: 2 } },
    });
    await expect(api.updateLexiconSettings("com.example.getPost", { tokenCost: 4 })).rejects.toMatchObject({ kind: "invalid" });
    expect(calls.some((c) => c.method === "POST")).toBe(false);
  });

  test("HAP-548: a project resource is locked unless the instance says it isn't", async () => {
    const edited = { at: "2026-11-29T12:00:00Z", by: "did:plc:staff" };
    const { api } = fakeInstance({
      "GET /admin/lexicons": {
        body: [
          { ...LEXICONS[1] },
          { ...LEXICONS[1], id: "com.example.listPosts", locked: false, edited_since_deploy: edited },
        ],
      },
      "GET /admin/scripts": {
        body: [{ id: "xrpc.query:com.example.getPost", script_type: "lua", description: null, layer: "project", path: "p.lua", updated_at: null, locked: false, edited_since_deploy: edited }],
      },
    });
    const [older, editable] = await api.listLexicons();
    expect(isLocked(older!)).toBe(true);
    expect(older!.editedSinceDeploy).toBeNull();
    expect(isLocked(editable!)).toBe(false);
    expect(editable!.editedSinceDeploy).toEqual(edited);
    const [script] = await api.listScripts();
    expect(isLocked(script!)).toBe(false);
    expect(script!.editedSinceDeploy).toEqual(edited);
    expect(isLocked({ source: "manual" })).toBe(false);
  });

  test("HAP-548: an unlocked project lexicon's settings ride on its upload", async () => {
    const { api, calls } = fakeInstance({
      "GET /admin/lexicons/com.example.getPost": { body: { ...LEXICONS[1], locked: false, lexicon_json: { lexicon: 1, id: "com.example.getPost", defs: {} } } },
      "POST /admin/lexicons": { body: { id: "com.example.getPost", revision: 2 } },
    });
    await api.updateLexiconSettings("com.example.getPost", { tokenCost: 4 });
    expect(calls.find((c) => c.method === "POST")?.url).toBe("/admin/lexicons");
  });

  test("HAP-548: the project's edits since its last deploy, with whether each still exists", async () => {
    const at = (h: number) => `2026-11-29T${String(h).padStart(2, "0")}:00:00Z`;
    const { api } = fakeInstance({
      "GET /admin/project": {
        body: {
          sha256: "x",
          origin: "dashboard",
          drift: [
            { kind: "lexicon", id: "com.example.getPost", path: "src/lexicons/getPost.json", at: at(1), by: "did:plc:a" },
            { kind: "script", id: "xrpc.query:com.example.gone", path: "src/gone.lua", at: at(3), by: "did:plc:a" },
            { kind: "labeler", id: "did:plc:l", path: "happyview.toml", key: ["labels", "subscribe"], at: at(2), by: "did:plc:b" },
          ],
          plugin_drift: [],
        },
      },
      "GET /admin/lexicons": { body: LEXICONS },
      "GET /admin/scripts": { body: [] },
    });
    const edits = (await api.listProjectEdits())!;
    expect(edits.map((e) => [e.kind, e.exists])).toEqual([
      ["script", false],
      ["labeler", false],
      ["lexicon", true],
    ]);
    expect(edits[1]!.key).toEqual(["labels", "subscribe"]);
    expect(edits[2]!.key).toEqual([]);
  });

  test("HAP-548: no project, one served from disk, or an older release has no edits to report", async () => {
    const none = fakeInstance({ "GET /admin/project": { status: 404, body: { error: "NoProject", message: "no project has been deployed to this instance" } } });
    expect(await none.api.listProjectEdits()).toBeNull();
    const disk = fakeInstance({ "GET /admin/project": { status: 409, body: { error: "ProjectFromFile", message: "served from disk" } } });
    expect(await disk.api.listProjectEdits()).toBeNull();
    const older = fakeInstance({ "GET /admin/project": { body: { sha256: "x", deployed_at: at0 } } });
    expect(await older.api.listProjectEdits()).toBeNull();
    const failing = fakeInstance({ "GET /admin/project": { status: 500, body: { error: "boom" } } });
    await expect(failing.api.listProjectEdits()).rejects.toBeInstanceOf(AdminApiError);
  });

  test("a plan limit's refusal carries the instance's upgrade link, and the limit is remembered", async () => {
    const reached = (body: Record<string, unknown>) =>
      fakeInstance({ "PUT /admin/settings/backfill_retention_days": { status: 403, body: { error: "LimitReached", limit: "log_retention_days", max: 3, message: "Your Small plan keeps logs for at most 3 days.", ...body } } });
    const ok = reached({ actionUrl: "https://happyproto.at/pricing", actionLabel: "Upgrade plan" });
    const refusal = await ok.api.setSetting("backfill_retention_days", "29").catch((e: unknown) => e);
    expect(refusal).toBeInstanceOf(AdminApiError);
    expect(refusal).toMatchObject({
      kind: "forbidden",
      code: "LimitReached",
      message: "Your Small plan keeps logs for at most 3 days.",
      planLimit: { limit: "log_retention_days", max: 3, action: { url: "https://happyproto.at/pricing", label: "Upgrade plan" } },
    });
    expect(ok.api.knownPlanLimit("log_retention_days")?.max).toBe(3);
    expect(ok.api.knownPlanLimit("seats")).toBeUndefined();
    // Only an https link with a label is offered.
    for (const bad of [{ actionUrl: "javascript:alert(1)", actionLabel: "Upgrade" }, { actionUrl: "http://x.example/up", actionLabel: "Upgrade" }, { actionUrl: "https://x.example/up" }, {}]) {
      const r = reached(bad);
      const e = (await r.api.setSetting("backfill_retention_days", "29").catch((e: unknown) => e)) as AdminApiError;
      expect(e.planLimit?.action).toBeUndefined();
      expect(e.message).toBe("Your Small plan keeps logs for at most 3 days.");
    }
  });

  test("a timestamp HappyView sends without a zone is UTC, not local time (test4 write flows)", async () => {
    expect(instant("2026-12-01 15:37:20")).toBe("2026-12-01T15:37:20Z");
    expect(instant("2026-12-01T15:37:20.5")).toBe("2026-12-01T15:37:20.5Z");
    expect(instant("2026-12-01T15:37:20.087280509+00:00")).toBe("2026-12-01T15:37:20.087280509+00:00");
    expect(instant(null)).toBeNull();
    const { api } = fakeInstance({
      "GET /admin/lexicons/com.example.post": {
        body: { ...LEXICONS[0], created_at: "2026-12-01T15:37:20.087280509+00:00", updated_at: "2026-12-01 15:37:20", lexicon_json: { lexicon: 1, id: "com.example.post", defs: {} } },
      },
    });
    const lexicon = await api.getLexicon("com.example.post");
    expect(Date.parse(lexicon.updatedAt!)).toBe(Date.parse(lexicon.createdAt!) - 87);
  });

  test("spaces or their inspector turned off read as the instance's setting, not a refusal (test4 live check)", async () => {
    const off = fakeInstance({ "GET /admin/spaces?limit=25": { status: 403, body: { error: "SpaceInspectorDisabled", message: "Space inspector is disabled on this instance" } } });
    expect(await off.api.listSpaces()).toEqual({ spaces: [], unavailable: "Space inspector is disabled on this instance" });
    const none = fakeInstance({ "GET /admin/spaces?limit=25": { status: 404, body: { error: "FeatureDisabled", message: "Spaces are not enabled" } } });
    expect((await none.api.listSpaces()).unavailable).toBe("Spaces are not enabled");
    const refused = fakeInstance({ "GET /admin/spaces?limit=25": { status: 403, body: { error: "Missing permission: spaces:read" } } });
    await expect(refused.api.listSpaces()).rejects.toMatchObject({ kind: "forbidden" });
  });

  test("beta.35: no service identity set up reads as null, not a crash", async () => {
    const { api } = fakeInstance({ "GET /admin/service-identity": { body: null } });
    expect(await api.getServiceIdentity()).toBeNull();
  });

  test("beta.35: deleting an uploaded lexicon can delete its records, as a job", async () => {
    const { api, calls } = fakeInstance({
      "DELETE /admin/lexicons/com.example.post?delete_records=true": { status: 202, body: { job_id: "j1", collection: "com.example.post" } },
      "DELETE /admin/lexicons/com.example.post": { status: 204 },
    });
    expect(await api.deleteLexicon("com.example.post", "manual", { deleteRecords: true })).toEqual({ jobId: "j1" });
    expect(await api.deleteLexicon("com.example.post", "manual")).toEqual({ jobId: undefined });
    expect(calls.map((c) => c.url)).toEqual(["/admin/lexicons/com.example.post?delete_records=true", "/admin/lexicons/com.example.post"]);
  });

  test("beta.35: space lexicons keep their type; declared ones are marked", async () => {
    const { api } = fakeInstance({
      "GET /admin/lexicons": { body: [{ ...LEXICONS[0], id: "com.example.space", lexicon_type: "space", declared: true }] },
    });
    const [space] = await api.listLexicons();
    expect(space).toMatchObject({ type: "space", declared: true });
  });

  test("HAP-548: a refused edit shows the instance's own reason", async () => {
    const { api } = fakeInstance({
      "DELETE /admin/lexicons/com.example.getPost": { status: 400, body: { error: "the project would not build with this change, so nothing was changed: scripts/getPost.lua: refers to com.example.getPost" } },
    });
    await expect(api.deleteLexicon("com.example.getPost", "project")).rejects.toMatchObject({ message: expect.stringContaining("would not build") });
  });

  test("service access is all or specific, and anything else is unknown", async () => {
    const { api } = fakeInstance({
      "GET /admin/lexicons/com.example.getPost/services": {
        body: [
          { id: 1, fragment_id: "#a", service_type: "X", access_mode: "all" },
          { id: 2, fragment_id: "#b", service_type: "X", access_mode: "specific" },
          { id: 3, fragment_id: "#c", service_type: "X", access_mode: "someday" },
        ],
      },
    });
    expect((await api.listLexiconServices("com.example.getPost")).map((s) => s.access)).toEqual(["all", "specific", "unknown"]);
  });

  test("a script that didn't run shows 0 runs; unreadable metrics show nothing", async () => {
    const scripts = { body: [{ id: "xrpc.query:com.example.getPost", script_type: "lua", description: null, updated_at: null }] };
    const ran = fakeInstance({ "GET /admin/scripts": scripts, "GET /admin/metrics/scripts?window=24h": { body: { scripts: [] } } });
    expect((await ran.api.listScripts())[0]!.stats?.runs).toBe(0);
    const refused = fakeInstance({ "GET /admin/scripts": scripts, "GET /admin/metrics/scripts?window=24h": { status: 403, body: {} } });
    expect((await refused.api.listScripts())[0]!.stats).toBeUndefined();
  });

  test("the list doesn't wait for slow DNS", async () => {
    const { api } = fakeInstance({
      "GET /admin/lexicons": { body: LEXICONS },
      "GET /admin/lexicon-publishing/dns": (() => new Promise<never>(() => {})) as unknown as () => never,
    });
    const list = await api.listLexicons();
    expect(list[0]!.authority.did).toBeNull();
  });

  test("rate_limited reads true when an older instance leaves it out, and is kept across saves", async () => {
    const row = { id: "com.example.getPost", revision: 1, lexicon_type: "query", token_cost: 2, backfill: false, layer: "manual" };
    const old = fakeInstance({ "GET /admin/lexicons/com.example.getPost": { body: row } });
    expect((await old.api.getLexicon("com.example.getPost")).settings.rateLimited).toBe(true);

    const { api, calls } = fakeInstance({
      "GET /admin/lexicons/com.example.getPost": { body: { ...row, rate_limited: false } },
      "POST /admin/lexicons": { body: { id: "com.example.getPost", revision: 2 } },
    });
    await api.updateLexiconSettings("com.example.getPost", { rateLimited: true });
    expect(calls.at(-1)!.body).toMatchObject({ rate_limited: true, token_cost: 2 });
    await api.saveLexicon({ id: "com.example.getPost" });
    expect(calls.at(-1)!.body).not.toHaveProperty("rate_limited");
  });

  test("pausing a labeler is a PATCH, and adding one a POST", async () => {
    const { api, calls } = fakeInstance({
      "PATCH /admin/labelers/did%3Aplc%3Aa": { status: 204 },
      "POST /admin/labelers": { status: 204 },
      "POST /admin/api-keys": { body: { id: "k", name: "n", key: "hv_secret", key_prefix: "hv_secr", permissions: ["stats:read"] } },
    });
    await api.setLabelerPaused("did:plc:a", true);
    expect(calls.at(-1)).toEqual({ method: "PATCH", url: "/admin/labelers/did%3Aplc%3Aa", body: { status: "paused" } });
    await api.addLabeler("did:plc:b");
    expect(calls.at(-1)).toEqual({ method: "POST", url: "/admin/labelers", body: { did: "did:plc:b" } });
    const created = await api.createApiKey("n", ["stats:read"]);
    expect(created.secret).toBe("hv_secret");
    expect(created.key.prefix).toBe("hv_secr");
  });
});

describe("the lexicon list's params (HAP-623, happyview#610)", () => {
  test("counts come with the list when the instance sends them, and a page carries its cursor", async () => {
    const { api, calls } = fakeInstance({
      "GET /admin/lexicons": { body: { lexicons: [{ ...LEXICONS[0], record_count: 7 }], cursor: "c1" } },
      "GET /admin/scripts": { body: [] },
      "GET /admin/lexicon-publishing": { body: { lexicons: [] } },
      "GET /admin/lexicon-publishing/dns": { body: { authorities: [] } },
    });
    const page = await api.listLexiconPage({ q: "post", type: "record", sort: "updated_at", dir: "desc", limit: 1 });
    expect(page.cursor).toBe("c1");
    expect(page.lexicons.map((l) => [l.nsid, l.recordCount])).toEqual([["com.example.post", 7]]);
    expect(calls.find((c) => c.url.startsWith("/admin/lexicons?"))?.url).toBe("/admin/lexicons?q=post&type=record&sort=updated_at&dir=desc&counts=true&limit=1");
    // Counted by the list itself: no per-collection count.
    expect(calls.some((c) => c.url.startsWith("/admin/stats"))).toBe(false);
  });

  test("an older instance answers with everything and no counts: the old counts fill in", async () => {
    const { api, calls } = fakeInstance({
      "GET /admin/lexicons": { body: LEXICONS },
      "GET /admin/scripts": { body: [] },
      "GET /admin/stats": { body: { total_records: 42, collections: [{ collection: "com.example.post", count: 42 }] } },
      "GET /admin/lexicon-publishing": { body: { lexicons: [] } },
      "GET /admin/lexicon-publishing/dns": { body: { authorities: [] } },
    });
    const page = await api.listLexiconPage({ limit: 500 });
    expect(page.cursor).toBeNull();
    expect(page.lexicons.find((l) => l.nsid === "com.example.post")?.recordCount).toBe(42);
    expect(calls.some((c) => c.url.startsWith("/admin/stats"))).toBe(true);
  });

  test("a viewer the instance won't count for gets the list uncounted, asked once", async () => {
    const { api, calls } = fakeInstance({
      "GET /admin/lexicons?counts=true": { status: 403, body: { error: "records:read" } },
      "GET /admin/lexicons": { body: LEXICONS },
      "GET /admin/scripts": { body: [] },
      "GET /admin/lexicon-publishing": { body: { lexicons: [] } },
      "GET /admin/lexicon-publishing/dns": { body: { authorities: [] } },
    });
    expect((await api.listLexicons()).map((l) => l.nsid)).toEqual(["com.example.post", "com.example.getPost"]);
    await api.listLexicons();
    expect(calls.filter((c) => c.url === "/admin/lexicons?counts=true")).toHaveLength(1);
  });
});

describe("the other HAP-623 lists (happyview#611–#613)", () => {
  test("records: filters go as the instance names them, and an older release's unfiltered page is filtered here", async () => {
    const row = (did: string, at: string, title: string) => ({ uri: `at://${did}/com.example.post/1`, did, collection: "com.example.post", rkey: "1", cid: "c", indexed_at: at, record: { title } });
    const { api, calls } = fakeInstance({
      "GET /admin/records": { body: { records: [row("did:plc:a", "2026-12-01T10:00:00Z", "hi"), row("did:plc:b", "2026-12-01T11:00:00Z", "hi")], cursor: "25" } },
    });
    const page = await api.listRecords("com.example.post", { did: "did:plc:a", after: "2026-12-01T00:00:00.000Z", field: "title", value: "hi", dir: "asc", limit: 25 });
    expect(calls[0]!.url).toBe(
      "/admin/records?collection=com.example.post&limit=25&did=did%3Aplc%3Aa&after=2026-12-01T00%3A00%3A00.000Z&field=title&value=hi&sort=indexed_at&dir=asc",
    );
    expect(page.records.map((r) => r.did)).toEqual(["did:plc:a"]);
    expect(page.unfiltered).toBe(true);
  });

  test("jobs: backfills come among the jobs, with their own controls; a key without backfill:read gets the jobs alone", async () => {
    const backfill = { id: "bf1", collection: "com.example.post", did: null, scope: "collection", status: "running", created_at: at0, total_repos: 10, processed_repos: 4, stage: "repos", error: null };
    const { api, calls } = fakeInstance({
      "GET /admin/jobs": {
        body: { jobs: [{ id: "bf1", job_type: "happyview.backfill", status: "running", input: {}, progress: {}, result: null, error: null, created_by: "", attempt: 1, started_at: null, completed_at: null, created_at: at0, backfill }], cursor: null },
      },
      "POST /admin/backfill/bf1/cancel": { status: 204 },
    });
    const page = await api.listJobs({ includeBackfills: true, type: "happyview.backfill", q: "bf", dir: "asc", limit: 25 });
    expect(calls[0]!.url).toBe("/admin/jobs?limit=25&type=happyview.backfill&q=bf&sort=created_at&dir=asc&include=backfills");
    expect(page.backfillsMerged).toBe(true);
    expect(page.jobs[0]!.summary?.processed).toBe(4);
    await api.cancelJob("bf1");
    expect(calls.at(-1)!.url).toBe("/admin/backfill/bf1/cancel");

    const refused = fakeInstance({
      "GET /admin/jobs?limit=25&include=backfills": { status: 403, body: { error: "backfill:read" } },
      "GET /admin/jobs": { body: { jobs: [], cursor: null } },
    });
    const alone = await refused.api.listJobs({ includeBackfills: true, limit: 25 });
    expect(alone.backfillsMerged).toBe(false);
    expect(refused.calls.map((c) => c.url)).toEqual(["/admin/jobs?limit=25&include=backfills", "/admin/jobs?limit=25"]);
  });

  test("clients, keys and linked repos: a bare array before paging, a cursor once paged", async () => {
    const { api, calls } = fakeInstance({
      "GET /admin/api-keys": { body: { api_keys: [{ id: "k1", name: "ci", key_prefix: "hv_1", permissions: ["lexicons:read"], created_at: at0, last_used_at: null, revoked_at: null }], cursor: "n" } },
      "GET /admin/linked-repos": { body: { linked_repos: [] } },
    });
    const keys = await api.pageApiKeys({ q: "ci", filters: { revoked: "false", permission: undefined }, sort: "name", dir: "asc", limit: 500 });
    expect(calls[0]!.url).toBe("/admin/api-keys?q=ci&revoked=false&sort=name&dir=asc&limit=500");
    expect(keys).toEqual({ items: [expect.objectContaining({ id: "k1", prefix: "hv_1" })], cursor: "n" });
    expect(await api.pageLinkedRepos({ limit: 500 })).toEqual({ items: [], cursor: null });
  });
});

describe("syncing the service entries to the PLC directory", () => {
  test("a did:plc syncs at once; an attached account requests a code, then submits it", async () => {
    const { api, calls } = fakeInstance({
      "POST /admin/service-entries/sync-plc": { status: 204 },
      "POST /admin/service-entries/sync-plc/request": { status: 204 },
      "POST /admin/service-entries/sync-plc/submit": { status: 204 },
    });
    await api.syncPlc();
    await api.requestSyncCode();
    await api.submitSyncCode("ABCDE-12345");
    expect(calls.map((c) => [c.url, c.body])).toEqual([
      ["/admin/service-entries/sync-plc", undefined],
      ["/admin/service-entries/sync-plc/request", undefined],
      ["/admin/service-entries/sync-plc/submit", { token: "ABCDE-12345" }],
    ]);
  });
});

describe("the identity-mode routes (spaces-fix's contract, Dec 3)", () => {
  test("off until the release takes them; on, each step goes where the contract says", async () => {
    const off = fakeInstance({});
    expect(off.api.capabilities.identityModes).toBe(false);
    const calls: { method: string; url: string; body?: unknown }[] = [];
    const routes: Record<string, { status?: number; body?: unknown; headers?: Record<string, string> }> = {
      "GET /admin/service-identity/setup": {
        body: {
          identity_mode: "attach_account",
          did: null,
          identity_configured: true,
          plc_verified: false,
          setup_complete: false,
          allowed_modes: { did_web: { ok: false, reason: "did:web is only available on the project's own HappyProto address." } },
          attach: { attached_account_did: "did:plc:acct", signed_in: true, code_requested: false },
        },
      },
      "PUT /admin/service-identity/mode": { status: 204 },
      "POST /admin/service-identity/setup/plc/register": { body: { did: "did:plc:new", created: false } },
      "POST /admin/service-identity/setup/attach/start": { body: { url: "https://pds.example/oauth/authorize?x=1", state: "s1" } },
      "POST /admin/service-identity/setup/plc/check": { status: 409, body: { error: "The DID document doesn't list this instance yet." } },
    };
    const api = createHappyViewAdapter({
      identityModes: true,
      send: async ({ method, path, json }: AdminRequest) => {
        calls.push({ method, url: path, body: json });
        const route = routes[`${method} ${path}`];
        if (!route) return new Response(JSON.stringify({ error: "not found" }), { status: 404 });
        return new Response(route.status === 204 ? null : JSON.stringify(route.body ?? null), { status: route.status ?? 200, headers: route.headers });
      },
    });
    expect(api.capabilities.identityModes).toBe(true);
    expect(await api.identitySetup.status()).toEqual({
      mode: "attach_account",
      configured: true,
      plcVerified: false,
      complete: false,
      allowed: { did_web: { ok: false, reason: "did:web is only available on the project's own HappyProto address." } },
      attach: { signedIn: true, codeRequested: false },
    });
    await api.identitySetup.changeMode("attach_account", "did:plc:acct", { expectedMode: "did_plc", confirmDid: "did:plc:old" });
    expect(calls.at(-1)).toEqual({
      method: "PUT",
      url: "/admin/service-identity/mode",
      body: { mode: "attach_account", attached_account_did: "did:plc:acct", expected_mode: "did_plc", confirm_did: "did:plc:old" },
    });
    expect(await api.identitySetup.registerPlc()).toEqual({ did: "did:plc:new" });
    expect(await api.identitySetup.attachSignIn("alice.test", "https://beta.dashboard.happyproto.at/projects/x/service-identity")).toEqual({
      url: "https://pds.example/oauth/authorize?x=1",
      state: "s1",
    });
    expect(calls.at(-1)!.body).toEqual({ identifier: "alice.test", return_to: "https://beta.dashboard.happyproto.at/projects/x/service-identity" });
    expect(await api.identitySetup.checkPlc()).toBe(false);
  });

  test("refusals say what to do: confirm the DID, someone else changed it, the PLC directory is busy", async () => {
    const api = createHappyViewAdapter({
      identityModes: true,
      send: async ({ path }: AdminRequest) =>
        path === "/admin/service-identity/mode"
          ? new Response(JSON.stringify({ error: "confirm", current_did: "did:plc:old", mode: "did_plc", warning: "The old DID stays registered at plc.directory." }), { status: 409 })
          : new Response(JSON.stringify({ error: "rate limited" }), { status: 429, headers: { "Retry-After": "30" } }),
    });
    const confirm = (await api.identitySetup.changeMode("did_web").catch((e: unknown) => e)) as AdminApiError;
    expect([confirm.code, confirm.message]).toEqual(["confirm", "The old DID stays registered at plc.directory."]);
    await expect(api.identitySetup.registerPlc()).rejects.toThrow("Try again in 30 seconds.");
  });
});

describe("service entry XRPC access routes", () => {
  test("PUT access_mode, POST and DELETE lexicon_ids, only what changed", async () => {
    const { api, calls } = fakeInstance({
      "PUT /admin/service-entries/7": { status: 204 },
      "POST /admin/service-entries/7/xrpcs": { status: 204 },
      "DELETE /admin/service-entries/7/xrpcs": { status: 204 },
    });
    await api.setServiceEntryAccess("7", "specific");
    await api.bindServiceEntryXrpcs("7", ["a.b.c"], []);
    expect(calls.map((c) => [c.method, c.url, c.body])).toEqual([
      ["PUT", "/admin/service-entries/7", { access_mode: "specific" }],
      ["POST", "/admin/service-entries/7/xrpcs", { lexicon_ids: ["a.b.c"] }],
    ]);
  });
});

describe("binding XRPCs in a safe order (review, Dec 3)", () => {
  test("removes go first, so a failed remove adds nothing and leaves the list no wider", async () => {
    const { api, calls } = fakeInstance({
      "DELETE /admin/service-entries/7/xrpcs": { status: 500, body: { error: "boom" } },
      "POST /admin/service-entries/7/xrpcs": { status: 204 },
    });
    await expect(api.bindServiceEntryXrpcs("7", ["new.one"], ["old.one"])).rejects.toThrow();
    expect(calls.map((c) => `${c.method} ${c.url}`)).toEqual(["DELETE /admin/service-entries/7/xrpcs"]);
  });
});

describe("editor declarations", () => {
  test("reads the files, revalidating against the ETag every time", async () => {
    const files = [{ path: "happyview/db.lua", contents: "---@meta happyview.db" }];
    const { api, calls } = fakeInstance({ "GET /admin/editor/declarations": { body: { language_id: "lua", files, notes: [] } } });
    expect(await api.getEditorDeclarations("lua")).toEqual(files);
    expect(calls).toEqual([{ method: "GET", url: "/admin/editor/declarations?language=lua", body: undefined, cache: "no-cache" }]);
  });

  test("a release without the route answers 404", async () => {
    const { api } = fakeInstance({});
    await expect(api.getEditorDeclarations("lua")).rejects.toMatchObject({ status: 404 });
  });
});

describe("plugin settings and dropped lexicons", () => {
  test("reads declared settings, and a release without them answers none", async () => {
    const { api } = fakeInstance({
      "GET /admin/plugins/search/settings": { body: { definitions: [{ key: "n", name: "N", type: "number", default: 5, min: 1, max: 9 }, { key: "c", name: "C", type: "color" }], values: { n: 5 }, stored: {} } },
    });
    expect(await api.getPluginSettings("search")).toEqual({ definitions: [{ key: "n", name: "N", description: null, type: "number", default: 5, min: 1, max: 9 }], stored: {} });
    expect(await api.getPluginSettings("old")).toEqual({ definitions: [], stored: {} });
  });

  test("saves every value as one PUT", async () => {
    const { api, calls } = fakeInstance({ "PUT /admin/plugins/search/settings": { body: { definitions: [], values: {}, stored: { n: 7 } } } });
    expect(await api.setPluginSettings("search", { n: 7, c: null })).toEqual({ definitions: [], stored: { n: 7 } });
    expect(calls).toEqual([{ method: "PUT", url: "/admin/plugins/search/settings", body: { values: { n: 7, c: null } } }]);
  });

  test("keeps or removes dropped lexicons by name", async () => {
    const { api, calls } = fakeInstance({ "POST /admin/plugins/search/dropped-lexicons": { body: { dropped_lexicons: [] } } });
    await api.releaseDroppedLexicons("search", { "a.b.c": "remove" });
    expect(calls.map((c) => `${c.method} ${c.url}`)).toEqual(["POST /admin/plugins/search/dropped-lexicons?remove_lexicons=a.b.c"]);
  });

  test("removal still names each disposal, with force", async () => {
    const { api, calls } = fakeInstance({ "DELETE /admin/plugins/p": { status: 204 } });
    await api.removePlugin("p", { force: true, lexicons: { "a.b.c": "keep" } });
    expect(calls.map((c) => c.url)).toEqual(["/admin/plugins/p?keep_lexicons=a.b.c&force=true"]);
  });
});

describe("the caller (GET /admin/me)", () => {
  test("maps the caller's own DID and permissions", async () => {
    const { api } = fakeInstance({ "GET /admin/me": { body: { did: "did:plc:me", is_super: false, permissions: ["lexicons:read", "scripts:read"] } } });
    expect(await api.getCaller()).toEqual({ did: "did:plc:me", isSuper: false, permissions: ["lexicons:read", "scripts:read"] });
  });

  test("a release without the route answers null; any other refusal is passed on", async () => {
    expect(await fakeInstance({}).api.getCaller()).toBeNull();
    await expect(fakeInstance({ "GET /admin/me": { status: 401, body: { error: "not authenticated" } } }).api.getCaller()).rejects.toMatchObject({ status: 401 });
  });
});

describe("backfills in detail, and job schedules", () => {
  const wire = {
    id: "bf1",
    collection: "com.example.post",
    did: null,
    scope: "network",
    source: "crawl",
    status: "completed",
    stage: "completed",
    total_repos: 10,
    resolved_repos: 9,
    processed_repos: 8,
    total_records: 120,
    error: null,
    started_at: null,
    completed_at: null,
    created_at: at0,
    discovery_complete: true,
    discovery_unfinished: [{ collection: "com.example.post", relay_cursor: "c1" }],
    recent_completions_limit: 1000,
    replay: null,
    hooks: null,
    hook_stats: { done: 120, failed: 2, timeouts: 1, dead_lettered: 1, rate_per_s: 0, avg_rate_per_s: 3.5, eta_s: null, script_share: 0.2 },
    rate_limited: 7,
    note: null,
  };

  test("a backfill keeps its own record: phases' counts, the cursor it stopped at, and the hook stats it kept", async () => {
    const { api } = fakeInstance({ "GET /admin/backfill/status": { body: [wire] } });
    const [job] = await api.listBackfills();
    expect(job!.backfill).toEqual({
      collection: "com.example.post",
      did: null,
      scope: "network",
      source: "crawl",
      stage: "completed",
      totalRepos: 10,
      resolvedRepos: 9,
      processedRepos: 8,
      totalRecords: 120,
      discoveryComplete: true,
      discoveryUnfinished: [{ collection: "com.example.post", relayCursor: "c1" }],
      recentCompletionsLimit: 1000,
      note: null,
      replay: null,
      hooks: { done: 120, failed: 2, timeouts: 1, deadLettered: 1, ratePerS: 0, avgRatePerS: 3.5, etaS: null, scriptShare: 0.2 },
      rateLimited: 7,
    });
  });

  test("a job's retries, its delay and its schedule", async () => {
    const { api } = fakeInstance({
      "GET /admin/jobs/j1": {
        body: { id: "j1", job_type: "reindex", status: "pending", input: {}, progress: {}, result: null, error: null, created_by: "did:plc:a", attempt: 1, started_at: null, completed_at: null, created_at: at0, retries: 1, max_retries: 3, not_before: Date.parse(at0), schedule_id: "nightly" },
      },
    });
    expect(await api.getJob("j1")).toMatchObject({ retries: 1, maxRetries: 3, notBefore: "2026-11-29T00:00:00.000Z", scheduleId: "nightly" });
  });

  test("start: the source and a relay cursor go as the API names them, and only when given", async () => {
    const { api, calls } = fakeInstance({ "POST /admin/backfill": { status: 201, body: { id: "bf2" } } });
    await api.startBackfill({ collection: "com.example.post", source: "crawl", relayCursor: "c1" });
    expect(calls.at(-1)!.body).toEqual({ collection: "com.example.post", source: "crawl", relay_cursor: "c1" });
    await api.startBackfill({});
    expect(calls.at(-1)!.body).toEqual({});
  });

  test("the accounts, data servers and failures behind a backfill, a page at a time; clearing its details", async () => {
    const { api, calls } = fakeInstance({
      "GET /admin/backfill/bf1/repos?phase=fetched&limit=25&cursor=9": { body: { repos: [{ did: "did:plc:a", pds_endpoint: "https://pds.example", status: "completed", records_fetched: 4 }], cursor: null } },
      "GET /admin/backfill/bf1/pds-summary": { body: { pds_endpoints: [{ pds_endpoint: "https://pds.example", total_repos: 3, completed_repos: 2, total_records: 40, rate_limited: 1 }] } },
      "GET /admin/backfill/bf1/errors?kind=timeout&limit=25": { body: { errors: [{ did: "did:plc:b", collection: null, phase: "fetch", kind: "timeout", message: "timed out", attempts: 3, last_at: "2026-11-29 00:00:00" }], cursor: "did:plc:b", counts: [], capped: false, cap: 50000 } },
      "GET /admin/backfill/bf1/errors?limit=1": { body: { errors: [], cursor: null, counts: [{ kind: "timeout", count: 4, retryable: true }], capped: true, cap: 50000 } },
      "DELETE /admin/backfill/bf1/details": { status: 204 },
      "DELETE /admin/backfill/details": { status: 204 },
    });
    expect(await api.backfillRepos("bf1", { phase: "fetched", cursor: "9" })).toEqual({ repos: [{ did: "did:plc:a", pdsEndpoint: "https://pds.example", recordsFetched: 4 }], cursor: null });
    expect(await api.backfillPdsSummary("bf1")).toEqual([{ pdsEndpoint: "https://pds.example", totalRepos: 3, completedRepos: 2, totalRecords: 40, rateLimited: 1 }]);
    expect(await api.backfillErrors("bf1", { kind: "timeout" })).toEqual({
      errors: [{ did: "did:plc:b", collection: null, message: "timed out", attempts: 3, lastAt: "2026-11-29T00:00:00Z" }],
      cursor: "did:plc:b",
    });
    expect(await api.backfillFailures("bf1")).toEqual({ counts: [{ kind: "timeout", count: 4, retryable: true }], capped: true, cap: 50000 });
    await api.clearBackfillDetails("bf1");
    await api.clearAllBackfillDetails();
    expect(calls.slice(-2).map((c) => `${c.method} ${c.url}`)).toEqual(["DELETE /admin/backfill/bf1/details", "DELETE /admin/backfill/details"]);
  });

  test("who backfills a collection, and what it says; a release without the route says nobody", async () => {
    const { api } = fakeInstance({
      "GET /admin/backfill/collections/com.example.post": {
        body: { collection: "com.example.post", executor: "network-store", summary: { message: "Held.", records: 12, state: "complete", retry_at: null } },
      },
    });
    expect(await api.backfillCollection("com.example.post")).toEqual({ executor: "network-store", summary: { message: "Held.", records: 12, state: "complete", retryAt: null } });
    expect(await api.backfillExecutor("com.example.post")).toBe("network-store");
    expect(await api.backfillCollection("com.example.like")).toEqual({ executor: null, summary: null });
  });

  test("schedules: listed, paused, resumed and deleted; none on a release without them", async () => {
    const schedule = {
      id: "nightly",
      job_type: "reindex",
      cron: "0 3 * * *",
      interval_secs: null,
      input: {},
      enabled: true,
      missed: "skip",
      max_retries: 2,
      backoff_ms: null,
      next_run_at: Date.parse(at0),
      last_job_id: null,
      last_run_at: null,
      created_by: "did:plc:a",
      created_at: at0,
      updated_at: at0,
      source: "project",
    };
    const { api, calls } = fakeInstance({
      "GET /admin/job-schedules": { body: { schedules: [schedule] } },
      "POST /admin/job-schedules/nightly/pause": { body: { ...schedule, enabled: false } },
      "POST /admin/job-schedules/nightly/resume": { body: schedule },
      "DELETE /admin/job-schedules/nightly": { status: 204 },
    });
    const [found] = await api.listJobSchedules();
    expect(found).toEqual({
      id: "nightly",
      jobType: "reindex",
      cron: "0 3 * * *",
      intervalSecs: null,
      input: {},
      enabled: true,
      missed: "skip",
      maxRetries: 2,
      backoffMs: null,
      nextRunAt: "2026-11-29T00:00:00.000Z",
      lastJobId: null,
      lastRunAt: null,
      createdBy: "did:plc:a",
      createdAt: at0,
      source: "project",
    });
    expect((await api.pauseJobSchedule("nightly")).enabled).toBe(false);
    expect((await api.resumeJobSchedule("nightly")).enabled).toBe(true);
    await api.deleteJobSchedule("nightly");
    expect(calls.map((c) => `${c.method} ${c.url}`).slice(1)).toEqual(["POST /admin/job-schedules/nightly/pause", "POST /admin/job-schedules/nightly/resume", "DELETE /admin/job-schedules/nightly"]);
    expect(await fakeInstance({}).api.listJobSchedules()).toEqual([]);
  });
});

describe("dead letters", () => {
  const row = {
    id: "7",
    lexicon_id: "",
    uri: "",
    did: "did:plc:a",
    collection: "",
    rkey: "",
    action: "account:delete",
    error: "boom",
    attempts: 3,
    created_at: at0,
    plugin_id: null,
  };

  test("listed by status and collection; what a dead letter doesn't have is null, not empty", async () => {
    const { api, calls } = fakeInstance({ "GET /admin/dead-letters": { body: { dead_letters: [row], cursor: null } } });
    const page = await api.listDeadLetters({ status: "all", collection: "com.example.post" });
    expect(calls[0]!.url).toBe("/admin/dead-letters?limit=25&resolved=all&collection=com.example.post");
    expect(page.deadLetters[0]).toEqual({
      id: "7",
      lexicon: null,
      uri: null,
      did: "did:plc:a",
      collection: null,
      action: "account:delete",
      error: "boom",
      attempts: 3,
      createdAt: at0,
      resolvedAt: undefined,
      pluginId: null,
    });
    await api.listDeadLetters();
    expect(calls.at(-1)!.url).toBe("/admin/dead-letters?limit=25&resolved=false");
  });

  test("one with its record; re-indexed", async () => {
    const { api, calls } = fakeInstance({
      "GET /admin/dead-letters/7": { body: { ...row, record: { text: "hi" } } },
      "POST /admin/dead-letters/7/reindex": { status: 204 },
    });
    expect((await api.getDeadLetter("7")).record).toEqual({ text: "hi" });
    await api.reindexDeadLetter("7");
    expect(calls.at(-1)!.url).toBe("/admin/dead-letters/7/reindex");
  });

  test("bulk: these, or every unresolved one in a collection; each one's outcome counted", async () => {
    const { api, calls } = fakeInstance({
      "POST /admin/dead-letters/bulk/retry": { body: { ok: false, succeeded: 1, failed: 1, results: [{ id: "1", ok: true }, { id: "2", ok: false, error: "label-arrival dead letters can't be retried" }] } },
      "POST /admin/dead-letters/bulk/dismiss": { body: { ok: true } },
    });
    expect(await api.bulkDeadLetters("retry", { ids: ["1", "2"] })).toEqual({ succeeded: 1, failed: 1, firstError: "label-arrival dead letters can't be retried" });
    expect(calls.at(-1)!.body).toEqual({ ids: ["1", "2"] });
    expect(await api.bulkDeadLetters("dismiss", { all: true, collection: "com.example.post" })).toEqual({ succeeded: null, failed: 0, firstError: null });
    expect(calls.at(-1)!.body).toEqual({ all: true, collection: "com.example.post" });
    expect(await api.bulkDeadLetters("dismiss", { ids: ["1", "2", "3"] })).toEqual({ succeeded: 3, failed: 0, firstError: null });
  });
});
