import { describe, expect, test } from "bun:test";
import { createFixtureAdapter } from "../data/fixtures";
import { createHappyViewAdapter, type AdminRequest } from "../data/happyview";
import { corePaths, resolveCoreRoute } from "../routes";
import { asksGeneric, clientProblem, formFrom, rateLimitLine, rateLimitOf, rateModeOf, withAtproto } from "./apiClients/clientRules";
import { splitList } from "./splitList";
import { parseAccounts } from "./jobs/backfill";
import { lexiconsFor, saveScriptEdit, scriptPatch, scriptProblem } from "./scripts/rules";

const NS = "games.gamesgamesgamesgames";
const fixtures = (mode?: "forbidden") => createFixtureAdapter({ mode, latencyMs: 0 });

function recorder(answer: Record<string, unknown> = {}, options: { rateLimitOff?: boolean; ruleEdits?: boolean } = {}) {
  const calls: { method: string; path: string; json?: unknown }[] = [];
  const api = createHappyViewAdapter({
    send: async ({ method, path, json }: AdminRequest) => {
      calls.push({ method, path, json });
      const body = answer[`${method} ${path}`];
      return new Response(body === undefined ? null : JSON.stringify(body), { status: body === undefined ? 204 : 200 });
    },
    extrasTimeoutMs: 50,
    ...options,
  });
  return { api, calls };
}

describe("script routes", () => {
  test("new, prefilled new and edit resolve, and round-trip through corePaths", () => {
    expect(resolveCoreRoute(corePaths.newScript())).toEqual({ screen: "new-script" });
    const id = `record.create:${NS}.game`;
    expect(resolveCoreRoute(corePaths.newScript(id))).toEqual({ screen: "new-script", id });
    expect(resolveCoreRoute(corePaths.editScript(id))).toEqual({ screen: "script-edit", id });
    expect(resolveCoreRoute(corePaths.script(id))).toEqual({ screen: "script", id });
    expect(resolveCoreRoute(`/scripts/${encodeURIComponent(id)}/edit/more`).screen).toBe("not-found");
  });
});

describe("the script form's rules", () => {
  test("a trigger only offers lexicons of its type", async () => {
    const lexicons = await fixtures().listLexicons();
    expect(lexiconsFor("xrpc.query", lexicons).every((l) => l.type === "query")).toBe(true);
    expect(lexiconsFor("record.create", lexicons).every((l) => l.type === "record")).toBe(true);
    expect(lexiconsFor("job.run", lexicons)).toEqual([]);
  });

  test("needs what its trigger names, a body and a short description", () => {
    expect(scriptProblem({ missing: "Pick a lexicon.", body: "x", description: "" })).toBe("Pick a lexicon.");
    expect(scriptProblem({ missing: null, body: "  ", description: "" })).toBe("A script needs a body.");
    expect(scriptProblem({ missing: null, body: "x", description: "d".repeat(301) })).toContain("300");
    expect(scriptProblem({ missing: null, body: "x", description: "" })).toBeNull();
  });
});

describe("what a script edit sends", () => {
  const initial = { language: "lua", body: "return nil", description: "old" };

  test("a description edit leaves the body out, so an unmigrated body isn't rechecked", () => {
    expect(scriptPatch(initial, { ...initial, description: "new " })).toEqual({ description: "new" });
  });

  test("an emptied description clears it", () => {
    expect(scriptPatch(initial, { ...initial, description: "  " })).toEqual({ description: null });
  });

  test("a body edit sends the body alone", () => {
    expect(scriptPatch(initial, { ...initial, body: "return 1" })).toEqual({ body: "return 1" });
  });

  test("a whitespace-only description change sends nothing", () => {
    expect(scriptPatch(initial, { ...initial, description: " old  " })).toEqual({});
  });

  test("a language change sends the body with it", () => {
    expect(scriptPatch(initial, { ...initial, language: "typescript" })).toEqual({ language: "typescript", body: "return nil" });
  });
});

describe("script create, edit and delete (fixtures)", () => {
  test("an edit keeps what it doesn't name, and clears a nulled description", async () => {
    const api = fixtures();
    const id = `record.delete:${NS}.game`;
    await api.saveScript({ id, language: "lua", body: "return nil", description: "d" });
    await api.updateScript(id, { description: "e" });
    expect(await api.getScript(id)).toMatchObject({ language: "lua", body: "return nil", description: "e" });
    await api.updateScript(id, { body: "return 1", description: null });
    const after = await api.getScript(id);
    expect(after.body).toBe("return 1");
    expect(after.description).toBeUndefined();
    await expect(api.updateScript(id, { language: "typescript" })).rejects.toMatchObject({ kind: "invalid" });
    await expect(api.updateScript(`record.create:${NS}.nope`, { description: "x" })).rejects.toMatchObject({ kind: "not-found" });
    await expect(api.updateScript(id, {})).rejects.toMatchObject({ kind: "invalid" });
  });

  test("adds, replaces and deletes a manual script", async () => {
    const api = fixtures();
    const id = `record.delete:${NS}.game`;
    await api.saveScript({ id, language: "lua", body: "return nil" });
    expect((await api.getScript(id)).body).toBe("return nil");
    await api.saveScript({ id, language: "typescript", body: "export {}", description: "d" });
    expect(await api.getScript(id)).toMatchObject({ language: "typescript", description: "d", source: "manual" });
    await api.deleteScript(id);
    await expect(api.getScript(id)).rejects.toMatchObject({ kind: "not-found" });
  });

  test("a deployed project's script is deletable here (HAP-548)", async () => {
    const api = fixtures();
    const id = `xrpc.query:${NS}.getGame`;
    await api.deleteScript(id);
    expect((await api.listScripts()).some((s) => s.id === id)).toBe(false);
  });

  test("a forbidden instance refuses every write", async () => {
    const api = fixtures("forbidden");
    await expect(api.saveScript({ id: `record.create:${NS}.game`, language: "lua", body: "x" })).rejects.toMatchObject({ kind: "forbidden" });
    await expect(api.startBackfill({})).rejects.toMatchObject({ kind: "forbidden" });
    await expect(api.createApiClient({ name: "a", type: "public", clientIdUrl: "https://a", clientUri: "https://a", redirectUris: ["https://a"] })).rejects.toMatchObject({ kind: "forbidden" });
  });
});

describe("backfills", () => {
  test("accounts split on lines, commas and spaces, without @ or repeats", () => {
    expect(parseAccounts("did:plc:a\n@alice.example.com, did:plc:a  bob.test")).toEqual(["did:plc:a", "alice.example.com", "bob.test"]);
    expect(parseAccounts("  \n ")).toEqual([]);
  });

  test("a started backfill is the newest job, running", async () => {
    const api = fixtures();
    const { jobId } = await api.startBackfill({ collection: `${NS}.game` });
    const job = await api.getJob(jobId);
    expect(job).toMatchObject({ type: "happyview.backfill", status: "running" });
    // Backfills are listed apart from other jobs, as HappyView does.
    expect((await api.listBackfills())[0]!.id).toBe(jobId);
  });

  test("the adapter leaves out what wasn't chosen", async () => {
    const { api, calls } = recorder({ "POST /admin/backfill": { id: "j1", status: "running" } });
    expect(await api.startBackfill({})).toEqual({ jobId: "j1" });
    expect(calls[0]).toEqual({ method: "POST", path: "/admin/backfill", json: {} });
    await api.startBackfill({ collection: "a.b.c", dids: ["did:plc:x"] });
    expect(calls[1]!.json).toEqual({ collection: "a.b.c", dids: ["did:plc:x"] });
  });
});

describe("scripts through the adapter", () => {
  test("an edit is a PATCH of only the fields it names, and null clears the description", async () => {
    const { api, calls } = recorder();
    await api.updateScript("record.create:a.b.c", { description: "d" });
    await api.updateScript("record.create:a.b.c", { description: null });
    await api.updateScript("record.create:a.b.c", { language: "lua", body: "y" });
    expect(calls).toEqual([
      { method: "PATCH", path: "/admin/scripts/record.create%3Aa.b.c", json: { description: "d" } },
      { method: "PATCH", path: "/admin/scripts/record.create%3Aa.b.c", json: { description: null } },
      { method: "PATCH", path: "/admin/scripts/record.create%3Aa.b.c", json: { script_type: "lua", body: "y" } },
    ]);
  });

  test("an edit PATCHes what changed, sends nothing when nothing did, and POSTs the whole script before the CORS fix", async () => {
    const initial = { language: "lua", body: "x", description: "d" };
    const patching = recorder({}, { ruleEdits: true });
    await saveScriptEdit(patching.api, "record.create:a.b.c", initial, { ...initial, description: "e" });
    await saveScriptEdit(patching.api, "record.create:a.b.c", initial, { ...initial, description: "d " });
    expect(patching.calls).toEqual([{ method: "PATCH", path: "/admin/scripts/record.create%3Aa.b.c", json: { description: "e" } }]);
    const older = recorder();
    await saveScriptEdit(older.api, "record.create:a.b.c", initial, { ...initial, description: "e" });
    expect(older.calls).toEqual([{ method: "POST", path: "/admin/scripts", json: { id: "record.create:a.b.c", script_type: "lua", body: "x", description: "e" } }]);
  });

  test("a new script is a POST upsert", async () => {
    const { api, calls } = recorder();
    await api.saveScript({ id: "record.create:a.b.c", language: "lua", body: "x" });
    await api.saveScript({ id: "record.create:a.b.c", language: "lua", body: "y", description: "d" });
    await api.deleteScript("record.create:a.b.c");
    expect(calls).toEqual([
      { method: "POST", path: "/admin/scripts", json: { id: "record.create:a.b.c", script_type: "lua", body: "x" } },
      { method: "POST", path: "/admin/scripts", json: { id: "record.create:a.b.c", script_type: "lua", body: "y", description: "d" } },
      { method: "DELETE", path: "/admin/scripts/record.create%3Aa.b.c", json: undefined },
    ]);
  });
});

describe("API clients", () => {
  const form = { name: "Game", type: "confidential" as const, clientIdUrl: "https://g.example/meta.json", clientUri: "https://g.example", redirects: "https://g.example/cb", origins: "", scopes: "", spaceConsent: null, rateMode: "default" as const, capacity: "", refill: "" };

  test("the form wants a name and web addresses; redirects are optional", () => {
    expect(clientProblem(form)).toBeNull();
    expect(clientProblem({ ...form, name: " " })).toBe("Name the client.");
    expect(clientProblem({ ...form, redirects: "" })).toBeNull();
    expect(clientProblem({ ...form, clientUri: "g.example" })).toContain("g.example");
    expect(clientProblem({ ...form, clientUri: "http://g.example" }, { httpsOnly: true })).toContain("http://g.example");
    expect(clientProblem({ ...form, type: "public" as never, redirects: "com.example.app:/cb\nhttp://127.0.0.1/cb" })).toBeNull();
    expect(splitList("https://a/cb\nhttps://b/cb")).toEqual(["https://a/cb", "https://b/cb"]);
  });

  test("atproto is always a scope, and transition:generic is flagged", () => {
    expect(withAtproto("")).toBe("atproto");
    expect(withAtproto("  transition:generic  atproto ")).toBe("atproto transition:generic");
    expect(withAtproto("repo:com.example.post")).toBe("atproto repo:com.example.post");
    expect(asksGeneric("atproto transition:generic")).toBe(true);
    expect(asksGeneric("atproto transition:generics")).toBe(false);
  });

  test("a confidential client's secret comes back once; a public one has none", async () => {
    const api = fixtures();
    const input = { name: "Game", type: "confidential" as const, clientIdUrl: "https://g/m.json", clientUri: "https://g", redirectUris: ["https://g/cb"] };
    const made = await api.createApiClient(input);
    expect(made.secret).toMatch(/^hvs_/);
    const listed = (await api.listApiClients()).find((c) => c.id === made.client.id)!;
    expect(JSON.stringify(listed)).not.toContain(made.secret!);
    expect((await api.createApiClient({ ...input, type: "public" })).secret).toBeNull();
  });

  test("disable and delete, but never the built-in client", async () => {
    const api = fixtures();
    const [first] = (await api.listApiClients()).filter((c) => !c.builtin);
    await api.setApiClientActive(first!.id, false);
    expect((await api.listApiClients()).find((c) => c.id === first!.id)!.active).toBe(false);
    await api.deleteApiClient(first!.id);
    expect((await api.listApiClients()).some((c) => c.id === first!.id)).toBe(false);
    await expect(api.deleteApiClient("builtin-hpy")).rejects.toMatchObject({ status: 409 });
    await expect(api.setApiClientActive("builtin-hpy", false)).rejects.toMatchObject({ status: 409 });
  });

  test("the adapter sends the documented fields and returns the secret without keeping it", async () => {
    const { api, calls } = recorder({
      "POST /admin/api-clients": { id: "01J", client_key: "hvc_k", client_secret: "hvs_s", name: "Game", client_id_url: "https://g/m.json" },
    });
    const made = await api.createApiClient({ name: "Game", type: "confidential", clientIdUrl: "https://g/m.json", clientUri: "https://g", redirectUris: ["https://g/cb"] });
    expect(calls[0]!.json).toEqual({ name: "Game", client_id_url: "https://g/m.json", client_uri: "https://g", redirect_uris: ["https://g/cb"], client_type: "confidential" });
    expect(made.secret).toBe("hvs_s");
    expect(JSON.stringify(made.client)).not.toContain("hvs_s");
    await api.setApiClientActive("01J", false);
    await api.deleteApiClient("01J");
    expect(calls.slice(1)).toEqual([
      { method: "PUT", path: "/admin/api-clients/01J", json: { is_active: false } },
      { method: "DELETE", path: "/admin/api-clients/01J", json: undefined },
    ]);
  });
});

describe("API clients' rate limit (HAP-460)", () => {
  const client = (extra: Partial<Parameters<typeof rateModeOf>[0]>) => ({ rateLimitEnabled: true, rateLimitCapacity: null, rateLimitRefill: null, ...extra });

  test("three states: on with the default, on with its own bucket, off", () => {
    expect(rateModeOf(client({}))).toBe("default");
    expect(rateModeOf(client({ rateLimitCapacity: 500, rateLimitRefill: 10 }))).toBe("custom");
    expect(rateModeOf(client({ rateLimitEnabled: false }))).toBe("off");
    // A release without the switch is always on.
    expect(rateModeOf(client({ rateLimitEnabled: undefined, rateLimitCapacity: 5, rateLimitRefill: 1 }))).toBe("custom");
    expect(rateLimitLine(client({ rateLimitEnabled: false }))).toBe("no limit");
    expect(rateLimitLine(client({}))).toBeNull();
  });

  test("custom needs a whole bucket of at least 1 and a refill above 0; other modes ignore the values", () => {
    expect(rateLimitOf({ rateMode: "custom", capacity: "500", refill: "0.5" })).toEqual({ mode: "custom", capacity: 500, refill: 0.5 });
    expect(rateLimitOf({ rateMode: "custom", capacity: "", refill: "1" })).toMatch(/bucket size/);
    expect(rateLimitOf({ rateMode: "custom", capacity: "1.5", refill: "1" })).toMatch(/bucket size/);
    expect(rateLimitOf({ rateMode: "custom", capacity: "5", refill: "0" })).toMatch(/refill rate/);
    expect(rateLimitOf({ rateMode: "off", capacity: "", refill: "" })).toEqual({ mode: "off" });
    expect(rateLimitOf({ rateMode: "default", capacity: "nope", refill: "" })).toEqual({ mode: "default" });
  });

  test("a copy mirrors the client but its metadata URL, and keeps the custom values to switch back to", async () => {
    const [web] = (await fixtures().listApiClients()).filter((c) => c.name === "Cartridge web");
    const copy = formFrom(web!, "duplicate");
    expect(copy).toMatchObject({ name: "Cartridge web (copy)", clientIdUrl: "", rateMode: "custom", capacity: "500", refill: "10", redirects: "https://cartridge.games/oauth/callback" });
    // Switching away and back loses nothing: the values stay in the form.
    expect(rateLimitOf({ ...copy, rateMode: "off" })).toEqual({ mode: "off" });
    expect(rateLimitOf({ ...copy, rateMode: "custom" })).toEqual({ mode: "custom", capacity: 500, refill: 10 });
    expect(formFrom(web!, "edit")).toMatchObject({ name: "Cartridge web", clientIdUrl: web!.clientIdUrl });
  });

  test("the adapter sends the switch only where the release has it, and clears the values unless custom", async () => {
    const on = recorder({ "POST /admin/api-clients": { id: "01J", client_key: "k", client_secret: null, name: "G", client_id_url: "https://g/m.json" } }, { rateLimitOff: true });
    const input = { name: "G", type: "public" as const, clientIdUrl: "https://g/m.json", clientUri: "https://g", redirectUris: ["https://g/cb"] };
    await on.api.createApiClient({ ...input, rateLimit: { mode: "off" } });
    expect(on.calls[0]!.json).toMatchObject({ rate_limit_enabled: false });
    expect(on.calls[0]!.json).not.toHaveProperty("rate_limit_capacity");
    await on.api.updateApiClient("01J", { rateLimit: { mode: "custom", capacity: 9, refill: 2 } });
    expect(on.calls[1]).toEqual({ method: "PUT", path: "/admin/api-clients/01J", json: { rate_limit_enabled: true, rate_limit_capacity: 9, rate_limit_refill_rate: 2 } });
    await on.api.updateApiClient("01J", { name: "H" });
    expect(on.calls[2]!.json).toEqual({ name: "H" });

    const old = recorder({ "POST /admin/api-clients": { id: "01J", client_key: "k", client_secret: null, name: "G", client_id_url: "https://g/m.json" } });
    await old.api.createApiClient({ ...input, rateLimit: { mode: "default" } });
    expect(old.calls[0]!.json).not.toHaveProperty("rate_limit_enabled");
    await expect(old.api.updateApiClient("01J", { rateLimit: { mode: "off" } })).rejects.toMatchObject({ kind: "invalid" });
    expect(old.api.capabilities.rateLimitOff).toBe(false);
  });

  test("the listing's rate_limit_mode decides the state; off keeps the old values for a switch back", async () => {
    const wire = { id: "c", client_key: "k", name: "C", client_id_url: "https://c/m.json", client_uri: "https://c", scopes: "atproto", is_active: true, created_at: "2026-12-01T00:00:00Z" };
    const { api } = recorder({ "GET /admin/api-clients": [{ ...wire, rate_limit_mode: "off", rate_limit_enabled: false, rate_limit_capacity: 9, rate_limit_refill_rate: 2 }] }, { rateLimitOff: true });
    const [client] = await api.listApiClients();
    expect(rateModeOf(client!)).toBe("off");
    expect(rateLimitLine(client!)).toBe("no limit");
    expect(formFrom(client!, "edit")).toMatchObject({ rateMode: "off", capacity: "9", refill: "2" });
  });

  test("the instance default's numbers come from /config, and their absence is no error", async () => {
    expect(await recorder({ "GET /config": { default_rate_limit_capacity: 100, default_rate_limit_refill_rate: 2 } }).api.getRateLimitDefaults()).toEqual({ capacity: 100, refill: 2 });
    expect(await recorder({ "GET /config": { other: 1 } }).api.getRateLimitDefaults()).toBeNull();
  });

  test("the fixtures store the three states", async () => {
    const api = fixtures();
    const [web] = (await api.listApiClients()).filter((c) => c.name === "Cartridge web");
    await api.updateApiClient(web!.id, { rateLimit: { mode: "off" } });
    // Off keeps the bucket, so switching back finds it.
    expect((await api.listApiClients()).find((c) => c.id === web!.id)).toMatchObject({ rateLimitEnabled: false, rateLimitCapacity: 500 });
    await expect(api.updateApiClient("builtin-hpy", { name: "x" })).rejects.toMatchObject({ status: 409 });
  });
});

describe("review fixes", () => {
  test("permissions group by category, in order", async () => {
    const { byCategory } = await import("./api/rules");
    const groups = byCategory([
      { key: "a:read", name: "", description: "", category: "A" },
      { key: "b:read", name: "", description: "", category: "B" },
      { key: "a:write", name: "", description: "", category: "A" },
    ]);
    expect(groups.map(([c, list]) => [c, list.map((p) => p.key)])).toEqual([
      ["A", ["a:read", "a:write"]],
      ["B", ["b:read"]],
    ]);
  });

  test("the adapter reads the instance's permission list", async () => {
    const { api } = recorder({ "GET /admin/permissions": { permissions: [{ key: "lexicons:read", name: "Read Lexicons", description: "d", category: "Lexicons" }], templates: [] } });
    expect(await api.listPermissions()).toEqual([{ key: "lexicons:read", name: "Read Lexicons", description: "d", category: "Lexicons" }]);
  });

  test("script metrics that are off say so, rather than reading as no runs", async () => {
    const { api } = recorder({ "GET /admin/metrics/scripts": { enabled: false, scripts: [] } });
    expect(await api.listScriptMetrics("24h")).toEqual({ enabled: false, scripts: [] });
  });
});

describe("API client space consent (HAP-547)", () => {
  const wire = (extra: Record<string, unknown> = {}) => [
    { id: "c1", client_key: "hvc_1", name: "Game", client_id_url: "https://g/m.json", client_uri: "https://g", scopes: "atproto", is_active: true, created_at: "t", ...extra },
  ];
  const adapter = (spaceConsent: boolean, list: unknown) => {
    const calls: { method: string; path: string; json?: unknown }[] = [];
    const api = createHappyViewAdapter({
      send: async ({ method, path, json }: AdminRequest) => {
        calls.push({ method, path, json });
        if (method === "GET") return new Response(JSON.stringify(list), { status: 200 });
        if (path === "/admin/api-clients") return new Response(JSON.stringify({ id: "c2", client_key: "k", client_secret: null, name: "N", client_id_url: "https://n/m.json" }), { status: 200 });
        return new Response(null, { status: 204 });
      },
      spaceConsent,
      extrasTimeoutMs: 50,
    });
    return { api, calls };
  };
  const input = { name: "N", type: "public" as const, clientIdUrl: "https://n/m.json", clientUri: "https://n", redirectUris: ["https://n/cb"], requireSpaceConsent: true };

  test("read only where the release has it; a missing field is unknown, not own app", async () => {
    expect((await adapter(true, wire({ require_space_consent: true })).api.listApiClients())[0]!.spaceConsent).toBe(true);
    expect((await adapter(true, wire({ require_space_consent: false })).api.listApiClients())[0]!.spaceConsent).toBe(false);
    expect((await adapter(true, wire()).api.listApiClients())[0]!.spaceConsent).toBeUndefined();
    expect((await adapter(false, wire({ require_space_consent: true })).api.listApiClients())[0]!.spaceConsent).toBeUndefined();
  });

  test("create sends it only where the release has it; a change is a PUT of the one field", async () => {
    const on = adapter(true, []);
    await on.api.createApiClient(input);
    expect((on.calls[0]!.json as Record<string, unknown>).require_space_consent).toBe(true);
    const off = adapter(false, []);
    await off.api.createApiClient(input);
    expect(off.calls[0]!.json as Record<string, unknown>).not.toHaveProperty("require_space_consent");
    await on.api.setApiClientSpaceConsent("c1", false);
    expect(on.calls.at(-1)).toEqual({ method: "PUT", path: "/admin/api-clients/c1", json: { require_space_consent: false } });
  });

  test("fixtures: new clients default to own app; the built-in client can't change", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const made = await api.createApiClient({ ...input, requireSpaceConsent: undefined });
    expect(made.client.spaceConsent).toBe(false);
    await api.setApiClientSpaceConsent(made.client.id, true);
    expect((await api.listApiClients()).find((c) => c.id === made.client.id)!.spaceConsent).toBe(true);
    await expect(api.setApiClientSpaceConsent("builtin-hpy", true)).rejects.toMatchObject({ status: 409 });
  });
});

describe("Jobs: HappyView's backfills (Trezy, Dec 2)", () => {
  const backfill = { id: "bf1", collection: "a.b.c", did: null, scope: "network", status: "running", stage: "fetching", total_repos: 200, processed_repos: 50, total_records: 1000, error: null, started_at: "2026-12-01 10:00:00", completed_at: null, created_at: "2026-12-01 10:00:00" };
  const job = { id: "j1", job_type: "reindex", status: "completed", input: null, progress: null, result: null, error: null, created_by: "did:plc:a", attempt: 1, started_at: null, completed_at: null, created_at: "2026-11-30T00:00:00Z" };
  const instance = () => {
    const calls: string[] = [];
    const api = createHappyViewAdapter({
      send: async ({ method, path, query }: AdminRequest) => {
        calls.push(`${method} ${path}`);
        const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });
        if (path === "/admin/jobs") return json({ jobs: query?.get("status") && query.get("status") !== "completed" ? [] : [job] });
        if (path === "/admin/backfill/status") return json([backfill]);
        if (path === "/admin/jobs/bf1") return json({ error: "NotFound", message: "no such job" }, 404);
        return new Response(null, { status: 204 });
      },
      extrasTimeoutMs: 50,
    });
    return { api, calls };
  };

  test("jobs and backfills are listed apart, so the jobs' pages stay whole", async () => {
    const { api } = instance();
    expect((await api.listJobs()).jobs.map((j) => j.id)).toEqual(["j1"]);
    const backfills = await api.listBackfills();
    expect(backfills.map((j) => [j.id, j.type])).toEqual([["bf1", "happyview.backfill"]]);
    expect(backfills[0]!.progress).toMatchObject({ processed: 50, total: 200, unit: "repos" });
  });

  test("a backfill list that errors doesn't stop an ordinary job's controls", async () => {
    const calls: string[] = [];
    const api = createHappyViewAdapter({
      send: async ({ method, path }: AdminRequest) => {
        calls.push(`${method} ${path}`);
        if (path === "/admin/backfill/status") return new Response(JSON.stringify({ error: "Internal" }), { status: 500 });
        return new Response(null, { status: 204 });
      },
      extrasTimeoutMs: 50,
    });
    await api.pauseJob("j1");
    expect(calls.at(-1)).toBe("POST /admin/jobs/j1/pause");
  });

  test("a backfill opens and is controlled through HappyView's backfill routes", async () => {
    const { api, calls } = instance();
    expect((await api.getJob("bf1")).type).toBe("happyview.backfill");
    // Known now: the next read skips /admin/jobs.
    const before = calls.filter((c) => c === "GET /admin/jobs/bf1").length;
    await api.getJob("bf1");
    expect(calls.filter((c) => c === "GET /admin/jobs/bf1").length).toBe(before);
    await api.pauseJob("bf1");
    await api.cancelJob("j1");
    expect(calls.filter((c) => c.startsWith("POST"))).toEqual(["POST /admin/backfill/bf1/pause", "POST /admin/jobs/j1/cancel"]);
  });
});

describe("Spaces and feature flags (Trezy, Dec 2)", () => {
  test("the sidebar leaves Spaces out while the inspector is off", async () => {
    const { coreNav } = await import("../shell/nav");
    const titles = (hide?: "spaces"[]) => coreNav("/p", { hide }).flatMap((g) => g.items.map((i) => i.title));
    expect(titles()).toContain("Spaces");
    expect(titles(["spaces"])).not.toContain("Spaces");
  });

  test("/config's features are read once, and a flag is flipped as its setting", async () => {
    const calls: string[] = [];
    const api = createHappyViewAdapter({
      send: async ({ method, path }: AdminRequest) => {
        calls.push(`${method} ${path}`);
        return new Response(JSON.stringify(path === "/config" ? { features: { spaces: true, space_inspector: false }, default_rate_limit_capacity: 100, default_rate_limit_refill_rate: 2 } : {}), { status: 200 });
      },
      extrasTimeoutMs: 50,
    });
    expect(await api.getFeatures()).toEqual({ spaces: true, spaceInspector: false });
    expect(await api.getRateLimitDefaults()).toEqual({ capacity: 100, refill: 2 });
    expect(calls.filter((c) => c === "GET /config")).toHaveLength(1);
    const flags = fixtures();
    await flags.setSetting("feature.spaces_enabled", "false");
    expect((await flags.listFeatureFlags()).find((f) => f.key === "feature.spaces_enabled")?.enabled).toBe(false);
  });
});

describe("General: list settings (Trezy, Dec 2)", () => {
  test("a JSON array reads as a list; anything else stays as it is", async () => {
    const { jsonList } = await import("./general/settings");
    expect(jsonList('["atproto","oauth"]')).toEqual(["atproto", "oauth"]);
    expect(jsonList("[]")).toEqual([]);
    expect(jsonList('[{"a":1}]')).toBeNull();
    expect(jsonList("30")).toBeNull();
    expect(jsonList("[broken")).toBeNull();
  });
});

describe("Feature flags through their own route (happyview#608)", () => {
  test("PUT /admin/feature-flags/{key}, and the setting on a release without it", async () => {
    const run = async (hasRoute: boolean) => {
      const calls: string[] = [];
      const api = createHappyViewAdapter({
        send: async ({ method, path }: AdminRequest) => {
          calls.push(`${method} ${path}`);
          if (path.startsWith("/admin/feature-flags/") && !hasRoute) return new Response(JSON.stringify({ error: "NotFound" }), { status: 404 });
          return new Response(null, { status: 204 });
        },
        extrasTimeoutMs: 50,
      });
      await api.setFeatureFlag("feature.space_inspector_enabled", true);
      return calls;
    };
    expect(await run(true)).toEqual(["PUT /admin/feature-flags/feature.space_inspector_enabled"]);
    expect(await run(false)).toEqual(["PUT /admin/feature-flags/feature.space_inspector_enabled", "PUT /admin/settings/feature.space_inspector_enabled"]);
  });
});
