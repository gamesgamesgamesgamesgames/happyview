import { describe, expect, test } from "bun:test";
import { createFixtureAdapter } from "../data/fixtures";
import { createHappyViewAdapter, type AdminRequest } from "../data/happyview";
import { formatDuration } from "../format";
import { corePaths, resolveCoreRoute } from "../routes";
import { coreNav, placeSettings } from "../shell/nav";
import { arrangeSettings, connectionBudget, settingProblem, uploadedLogo } from "./general/settings";
import { grantName } from "./linkedRepos/grants";
import { vacuumState, workerRows } from "./observability/health";

const fixtures = (mode?: "forbidden" | "empty") => createFixtureAdapter({ mode, latencyMs: 0 });

function recorder(answer: Record<string, unknown> = {}, platformManaged = false) {
  const calls: { method: string; path: string; json?: unknown }[] = [];
  const api = createHappyViewAdapter({
    send: async ({ method, path, json }: AdminRequest) => {
      calls.push({ method, path, json });
      const body = answer[`${method} ${path}`];
      return new Response(body === undefined ? null : JSON.stringify(body), { status: body === undefined ? 204 : 200 });
    },
    platformManaged,
    extrasTimeoutMs: 50,
  });
  return { api, calls };
}

describe("routes for the placed areas", () => {
  test("each tab has one address and round-trips", () => {
    expect(resolveCoreRoute(corePaths.serviceIdentity())).toEqual({ screen: "service-identity", tab: "identity" });
    expect(resolveCoreRoute(corePaths.serviceIdentity("oauth-keys"))).toEqual({ screen: "service-identity", tab: "oauth-keys" });
    expect(resolveCoreRoute(corePaths.serviceIdentity("domains"))).toEqual({ screen: "service-identity", tab: "domains" });
    expect(resolveCoreRoute(corePaths.linkedRepos())).toEqual({ screen: "linked-repos" });
    expect(resolveCoreRoute(corePaths.observability("jetstream"))).toEqual({ screen: "observability", tab: "jetstream" });
    expect(resolveCoreRoute(corePaths.observability("database"))).toEqual({ screen: "observability", tab: "database" });
    expect(resolveCoreRoute(corePaths.observability("compression"))).toEqual({ screen: "observability", tab: "compression" });
    expect(resolveCoreRoute(corePaths.general())).toEqual({ screen: "general", tab: "settings" });
    expect(resolveCoreRoute(corePaths.general("feature-flags"))).toEqual({ screen: "general", tab: "feature-flags" });
    // Pipeline took the bare address (Trezy, Dec 3), so the event log has its own; Pipeline has no second one.
    expect(resolveCoreRoute("/observability/pipeline").screen).toBe("not-found");
    expect(resolveCoreRoute("/general/settings").screen).toBe("not-found");
  });

  test("host Settings items sit where Trezy placed them", () => {
    const items = placeSettings(
      [
        { id: "general", item: { title: "General", icon: "sliders" } },
        { id: "team", item: { title: "Team", icon: "people" } },
      ],
      [
        { title: "Project", icon: "plus", after: "general" },
        { title: "Domains", icon: "plus", after: "team" },
        { title: "Usage", icon: "plus", after: "team" },
        { title: "Billing", icon: "plus" },
      ],
    );
    expect(items.map((i) => i.title)).toEqual(["General", "Project", "Team", "Domains", "Usage", "Billing"]);
    expect(items.some((i) => "after" in i)).toBe(false);
    const integrations = coreNav("/p").find((g) => g.id === "integrations")!;
    expect(integrations.items.map((i) => i.title).at(-1)).toBe("Linked Repos");
  });
});

describe("OAuth keys", () => {
  test("rotate publishes a pending key; immediate switches; the current key can't be revoked", async () => {
    const api = fixtures();
    const pending = await api.rotateOAuthKey(false);
    expect(pending.status).toBe("pending");
    expect(pending.activatesAt).not.toBeNull();
    expect((await api.rotateOAuthKey(false)).kid).toBe(pending.kid);
    const current = (await api.listOAuthKeys()).find((k) => k.status === "current")!;
    await expect(api.revokeOAuthKey(current.kid)).rejects.toMatchObject({ status: 400 });
    const now = await api.rotateOAuthKey(true);
    expect(now).toMatchObject({ kid: pending.kid, status: "current" });
    const keys = await api.listOAuthKeys();
    expect(keys.find((k) => k.kid === current.kid)!.status).toBe("retiring");
    expect((await api.revokeOAuthKey(current.kid)).sessionsDestroyed).toBe(128);
  });

  test("the adapter's paths and bodies", async () => {
    const { api, calls } = recorder({
      "GET /admin/oauth/instance-key": { keys: [{ kid: "k1", status: "current", created_at: "2026-01-01T00:00:00Z", activates_at: null, session_count: 3 }] },
      "POST /admin/oauth/instance-key/rotate": { kid: "k2", status: "pending", activates_at: "2026-01-01T01:15:00Z", orphaned_sessions: 0 },
      "DELETE /admin/oauth/instance-key/k1": { kid: "k1", sessions_destroyed: 3 },
    });
    expect(await api.listOAuthKeys()).toEqual([{ kid: "k1", status: "current", createdAt: "2026-01-01T00:00:00Z", activatesAt: null, sessionCount: 3 }]);
    await api.rotateOAuthKey(false);
    await api.rotateOAuthKey(true);
    expect(calls.slice(1, 3).map((c) => c.json)).toEqual([{}, { immediate: true }]);
    expect(await api.revokeOAuthKey("k1")).toEqual({ sessionsDestroyed: 3 });
  });
});

describe("instance domains", () => {
  test("add, promote and remove; the primary can't be removed", async () => {
    const api = fixtures();
    await expect(api.addDomain("https://x.example/path")).rejects.toMatchObject({ kind: "invalid" });
    const added = await api.addDomain("https://x.example");
    const primary = (await api.listDomains()).find((d) => d.primary)!;
    await expect(api.removeDomain(primary.id)).rejects.toMatchObject({ status: 400 });
    await api.setPrimaryDomain(added.id);
    expect((await api.listDomains()).filter((d) => d.primary).map((d) => d.id)).toEqual([added.id]);
    await api.removeDomain(primary.id);
    expect((await api.listDomains()).some((d) => d.id === primary.id)).toBe(false);
  });

  test("a platform-managed instance can't change domains here", () => {
    expect(recorder({}, true).api.capabilities.domainWrites).toBe(false);
    expect(recorder({}, false).api.capabilities.domainWrites).toBe(true);
  });

  test("the owner hands ownership on, except where the platform's account is the owner", async () => {
    expect(recorder({}, true).api.capabilities.ownerTransfer).toBe(false);
    const { api, calls } = recorder({}, false);
    expect(api.capabilities.ownerTransfer).toBe(true);
    await api.transferOwnership("u2");
    expect(calls).toEqual([{ method: "POST", path: "/admin/users/transfer-super", json: { target_user_id: "u2" } }]);
    const f = fixtures();
    const [owner, next] = await f.listTeam().then((team) => [team.find((m) => m.isSuper)!, team.find((m) => !m.isSuper)!]);
    await f.transferOwnership(next!.id);
    const after = await f.listTeam();
    expect(after.filter((m) => m.isSuper).map((m) => m.id)).toEqual([next!.id]);
    expect(after.find((m) => m.id === owner!.id)!.isSuper).toBe(false);
  });

  test("the adapter maps the wire shape", async () => {
    const { api, calls } = recorder({
      "GET /admin/domains": [{ id: "d1", url: "https://a.example", is_primary: true, created_at: "c", updated_at: "u" }],
      "POST /admin/domains": { id: "d2", url: "https://b.example", is_primary: false, created_at: "c", updated_at: "u" },
    });
    expect((await api.listDomains())[0]).toEqual({ id: "d1", url: "https://a.example", primary: true, createdAt: "c", updatedAt: "u" });
    await api.addDomain("https://b.example");
    await api.setPrimaryDomain("d2");
    await api.removeDomain("d1");
    expect(calls.slice(1)).toEqual([
      { method: "POST", path: "/admin/domains", json: { url: "https://b.example" } },
      { method: "POST", path: "/admin/domains/d2/primary", json: undefined },
      { method: "DELETE", path: "/admin/domains/d1", json: undefined },
    ]);
  });
});

describe("linked repos", () => {
  test("an invite's URL comes back once; only its hash is listed", async () => {
    const api = fixtures();
    const minted = await api.mintLinkedRepoInvite("lr-1", 3600);
    const listed = await api.listLinkedRepoInvites("lr-1");
    expect(listed).toHaveLength(1);
    expect(JSON.stringify(listed)).not.toContain(minted.url.split("token=")[1]!);
    await api.revokeLinkedRepoInvite("lr-1", listed[0]!.id);
    expect(await api.listLinkedRepoInvites("lr-1")).toEqual([]);
  });

  test("an open grant can't be authorized; atproto is added to scopes", async () => {
    const api = fixtures();
    await expect(api.authorizeLinkedRepo("lr-2")).rejects.toMatchObject({ status: 400 });
    const made = await api.createLinkedRepo({ scopes: "repo:com.example.note?action=create" });
    expect(made.scopes.startsWith("atproto ")).toBe(true);
    expect(grantName(made)).toBe("the open grant");
    await api.deleteLinkedRepo(made.id);
    expect((await api.listLinkedRepos()).some((r) => r.id === made.id)).toBe(false);
  });

  test("the adapter sends only what was given", async () => {
    const wire = { id: "g", did: null, handle: null, reason: null, scopes: "atproto x", status: "pending", last_error: null, last_refreshed_at: null, authorized_at: null, created_by: "did:plc:a", created_at: "c" };
    const { api, calls } = recorder({
      "POST /admin/linked-repos": wire,
      "POST /admin/linked-repos/g/invite": { invite_url: "https://i/start?token=t", expires_at: "e" },
      "POST /admin/linked-repos/g/authorize": { authorize_url: "https://pds/authorize" },
    });
    expect((await api.createLinkedRepo({ scopes: "x" })).status).toBe("pending");
    expect(calls[0]!.json).toEqual({ scopes: "x" });
    expect(await api.mintLinkedRepoInvite("g", 86400)).toEqual({ url: "https://i/start?token=t", expiresAt: "e" });
    expect(calls[1]!.json).toEqual({ expires_in: 86400 });
    expect(await api.authorizeLinkedRepo("g")).toBe("https://pds/authorize");
  });
});

describe("settings and flags", () => {
  test("known settings group in order, unknown ones last, flags elsewhere", () => {
    const groups = arrangeSettings([
      { key: "app_name", value: "Cartridge", source: "database" },
      { key: "mystery", value: "1", source: "env" },
      { key: "feature.spaces_enabled", value: "true", source: "database" },
    ]);
    expect(groups.map((g) => g.group)).toEqual(["identity", "backfill", "logging", "scripts", "rate limits", "spaces", "other"]);
    expect(groups[0]!.rows[0]!.setting?.value).toBe("Cartridge");
    expect(groups.at(-1)!.rows.map((r) => r.key)).toEqual(["mystery"]);
  });

  test("set is a PUT, reset a DELETE; a reset of an unstored value is refused", async () => {
    const { api, calls } = recorder();
    await api.setSetting("app_name", "Cartridge");
    await api.deleteSetting("app_name");
    expect(calls).toEqual([
      { method: "PUT", path: "/admin/settings/app_name", json: { value: "Cartridge" } },
      { method: "DELETE", path: "/admin/settings/app_name", json: undefined },
    ]);
    const f = fixtures();
    await expect(f.deleteSetting("logo_uri")).rejects.toMatchObject({ status: 404 });
    await expect(f.setSetting("script_metrics_enabled", "maybe")).rejects.toMatchObject({ status: 400 });
  });
});

describe("observability", () => {
  test("the database status maps, and a vacuum that can't fit says why", async () => {
    const { api } = recorder({
      "GET /admin/database/status": {
        backend: "sqlite",
        disk: { db_bytes: 100, wal_bytes: 10, db_fs_free: 50, temp_fs_free: 50, same_filesystem: true, db_path: "/d", temp_path: "/t" },
        feasibility: { status: "insufficient", needed: 110, available: 50, path: "/d" },
        vacuum: { requested_at: "r", attempt_started_at: null, completed_at: null, last_result: null },
        checkpoint: null,
        checkpoint_interval_secs: 300,
        wal_checkpoint_bytes: 0,
        plugin_sql_mode: null,
      },
    });
    const db = await api.getDatabaseStatus();
    expect(db.disk?.dbFree).toBe(50);
    const state = vacuumState(db);
    expect(state.armed).toBe(true);
    expect(state.blocked).toContain("/d");
    expect(state.done).toBe(false);
    expect(vacuumState({ ...db, feasibility: null }).blocked).toBe("This instance didn't say how much free space there is, so a vacuum can't be scheduled.");
    expect(vacuumState({ ...db, feasibility: { status: "ok" }, vacuum: { ...db.vacuum!, completedAt: "c" } })).toEqual({ armed: true, blocked: null, done: true });
  });

  test("vacuum arms with POST and disarms with DELETE; retrain names its collection", async () => {
    const { api, calls } = recorder({ "POST /admin/storage/retrain": { collection: "a.b.c", dict_id: 3 } });
    await api.scheduleVacuum(true);
    await api.scheduleVacuum(false);
    expect(await api.retrainCompression("a.b.c")).toEqual({ dictId: 3 });
    expect(calls.map((c) => `${c.method} ${c.path}`)).toEqual([
      "POST /admin/database/vacuum/schedule",
      "DELETE /admin/database/vacuum/schedule",
      "POST /admin/storage/retrain",
    ]);
    expect(calls[2]!.json).toEqual({ collection: "a.b.c" });
  });

  test("a worker on one event for a minute or more reads as retrying", () => {
    const rows = workerRows({
      protocol: "v2",
      host: "h",
      connected: true,
      compression: false,
      dictionaryId: null,
      appliedSeq: 1,
      appliedTimeUs: 1,
      lagMs: 1,
      workerQueueDepths: [0, 3],
      nowMs: 100_000,
      workerBusySinceMs: [null, 30_000],
    });
    expect(rows).toEqual([
      { worker: 1, queued: 0, busyMs: null, stuck: false },
      { worker: 2, queued: 3, busyMs: 70_000, stuck: true },
    ]);
    expect(formatDuration(95_000)).toBe("1m 35s");
    expect(formatDuration(840)).toBe("840 ms");
    expect(formatDuration(2 * 3600_000 + 5 * 60_000)).toBe("2h 5m");
  });

  test("a forbidden instance refuses the new reads and writes", async () => {
    const api = fixtures("forbidden");
    await expect(api.getJetstreamStatus()).rejects.toMatchObject({ kind: "forbidden" });
    await expect(api.rotateOAuthKey(false)).rejects.toMatchObject({ kind: "forbidden" });
    await expect(api.createLinkedRepo({ scopes: "x" })).rejects.toMatchObject({ kind: "forbidden" });
  });
});

describe("review fixes for the placed areas", () => {
  test("settings are checked before they're sent", async () => {
    expect(settingProblem("backfill_concurrent_pds", "number", "0")).toBe("Use 1 or more.");
    expect(settingProblem("backfill_concurrent_pds", "number", "4")).toBeNull();
    expect(settingProblem("backfill_retention_days", "number", "0")).toBeNull();
    expect(settingProblem("backfill_retention_days", "number", "99999")).toContain("36500");
    expect(settingProblem("client_uri", "url", "cartridge.games")).toContain("https://");
    expect(settingProblem("client_uri", "url", "http://cartridge.games", { httpsOnly: true })).toBe("Use an https URL.");
    expect(settingProblem("client_uri", "url", "https://cartridge.games")).toBeNull();
    expect(settingProblem("verbose_event_logging", "boolean", "maybe")).toBe("Choose on or off.");
  });

  test("a vacuum's free space is counted as HappyView counts it", async () => {
    const { vacuumNeeds } = await import("./observability/health");
    const disk = { dbBytes: 10 * 1024 ** 3, walBytes: 0, dbFree: null, tempFree: null, sameFilesystem: true, dbPath: "/d", tempPath: "/t" };
    expect(vacuumNeeds(disk)).toBe("22.0 GiB free on /d");
    expect(vacuumNeeds({ ...disk, sameFilesystem: false })).toBe("12.0 GiB free on /d and 12.0 GiB on /t");
  });

  test("only an https authorization URL is opened", async () => {
    const { safeAuthorizeUrl } = await import("./linkedRepos/grants");
    expect(safeAuthorizeUrl("https://pds.example/oauth/authorize?x=1")).toBe("https://pds.example/oauth/authorize?x=1");
    expect(() => safeAuthorizeUrl("javascript:alert(1)")).toThrow();
    expect(() => safeAuthorizeUrl("data:text/html,hi")).toThrow();
    expect(() => safeAuthorizeUrl("not a url")).toThrow();
  });

  test("a logo uploads as multipart, the file in its one part", async () => {
    const sent: AdminRequest[] = [];
    const api = createHappyViewAdapter({ send: async (request) => (sent.push(request), new Response(null, { status: 204 })), extrasTimeoutMs: 50 });
    await api.uploadLogo(new File([new Uint8Array([137, 80, 78, 71])], "logo.png", { type: "image/png" }));
    await api.removeLogo();
    expect(sent.map((r) => [r.method, r.path, r.json])).toEqual([
      ["PUT", "/admin/settings/logo", undefined],
      ["DELETE", "/admin/settings/logo", undefined],
    ]);
    const body = sent[0]!.body!;
    expect(body.contentType).toMatch(/^multipart\/form-data; boundary=/);
    const boundary = body.contentType.split("boundary=")[1]!;
    const head = new TextEncoder().encode(`--${boundary}\r\nContent-Disposition: form-data; name="logo"; filename="logo"\r\nContent-Type: image/png\r\n\r\n`);
    const tail = new TextEncoder().encode(`\r\n--${boundary}--\r\n`);
    expect([...body.bytes]).toEqual([...head, 137, 80, 78, 71, ...tail]);
  });

  test("an uploaded logo shows as the logo, not as two values", () => {
    const list = [
      { key: "logo_data", value: "iVBORw0KGgo=", source: "database" as const },
      { key: "logo_content_type", value: "image/png", source: "database" as const },
    ];
    expect(arrangeSettings(list).map((g) => g.group)).not.toContain("other");
    expect(uploadedLogo(list)).toBe("data:image/png;base64,iVBORw0KGgo=");
    expect(uploadedLogo([{ ...list[0]!}, { ...list[1]!, value: "text/html" }])).toBeNull();
    expect(uploadedLogo([])).toBeNull();
  });

  test("script limits take HappyView's ranges, and the caller budgets switch its two words", () => {
    const rows = arrangeSettings([]).flatMap((g) => g.rows);
    const limit = rows.find((r) => r.key === "script_instruction_limit")!;
    expect(settingProblem(limit.key, limit.kind, "999", { bounds: limit.bounds })).toBe("Use 1,000 to 1,000,000,000.");
    expect(settingProblem(limit.key, limit.kind, "1000000", { bounds: limit.bounds })).toBeNull();
    const budgets = rows.find((r) => r.key === "xrpc_caller_budgets")!;
    expect(settingProblem(budgets.key, budgets.kind, "per_caller", { switch: budgets.switch })).toBeNull();
    expect(settingProblem(budgets.key, budgets.kind, "true", { switch: budgets.switch })).toBe("Choose on or off.");
  });

  test("backfill concurrency is held to the database's connections, as HappyView sizes the pool", () => {
    const info = { backend: "postgres", serverMaxConnections: 200, mainPoolSize: 32, backfillPoolSize: 134, restartRecommended: false };
    expect(connectionBudget({ pds: 10, dids: 3, resolution: 100 }, info)).toEqual({ needed: 166, allowed: 200, backfill: 134 });
    expect(connectionBudget({ pds: 100, dids: 10, resolution: 100 }, info)).toEqual({ needed: 288, allowed: 200, backfill: 256 });
    expect(connectionBudget({ pds: 10, dids: 3, resolution: 100 }, { ...info, backend: "sqlite", serverMaxConnections: null })).toBeNull();
  });

  test("a setting the host locks reads as the host's", () => {
    const groups = arrangeSettings([{ key: "log_retention_days", value: "7", source: "platform" }]);
    expect(groups.at(-1)!.rows[0]!.setting?.source).toBe("platform");
  });
});

describe("server-supplied URLs", () => {
  test("only https opens, plus loopback http when allowed", async () => {
    const { safeUrl } = await import("../safeUrl");
    expect(safeUrl("https://a.example/x")).toBe("https://a.example/x");
    expect(safeUrl("http://a.example/x")).toBeNull();
    expect(safeUrl("http://127.0.0.1:3000/x")).toBeNull();
    expect(safeUrl("http://127.0.0.1:3000/x", { allowLoopbackHttp: true })).toBe("http://127.0.0.1:3000/x");
    expect(safeUrl("http://localhost/x", { allowLoopbackHttp: true })).toBe("http://localhost/x");
    expect(safeUrl("http://evil.example/x", { allowLoopbackHttp: true })).toBeNull();
    expect(safeUrl("javascript:alert(1)", { allowLoopbackHttp: true })).toBeNull();
    expect(safeUrl("data:text/html,x")).toBeNull();
    expect(safeUrl("/relative")).toBeNull();
    expect(safeUrl("/auth/reauth?x=1", { sameOrigin: "http://127.0.0.1:3000" })).toBe("http://127.0.0.1:3000/auth/reauth?x=1");
    expect(safeUrl("https://pds.example/authorize", { sameOrigin: "http://127.0.0.1:3000" })).toBe("https://pds.example/authorize");
    expect(safeUrl("http://evil.example/x", { sameOrigin: "http://127.0.0.1:3000" })).toBeNull();
    expect(safeUrl("javascript:alert(1)", { sameOrigin: "https://a.example" })).toBeNull();
  });

  test("authorization refuses loopback http unless allowed", async () => {
    const { safeAuthorizeUrl } = await import("./linkedRepos/grants");
    expect(() => safeAuthorizeUrl("http://127.0.0.1/authorize", false)).toThrow();
    expect(safeAuthorizeUrl("http://127.0.0.1/authorize", true)).toBe("http://127.0.0.1/authorize");
  });
});
