import { describe, expect, test } from "bun:test";
import { createFixtureAdapter } from "../data/fixtures";
import { createHappyViewAdapter, type AdminRequest } from "../data/happyview";
import { acceptance, attention, capabilitiesByRisk, manifestUrlProblem, newCapabilities, originBody, toInstalled } from "../data/plugins";
import { applyList, passes, type ListState } from "@happyview/design-system/behaviors";
import { matchesSearch, permissionDiff, togglePermission } from "../ui/permissionRules";
import { proxyPatternProblem, proxyToSave, splitPatterns } from "./api/rules";
import { coverageOf, coverageText, covers, patternProblem, ruleLocked } from "./integrations/rules";

const fixtures = () => createFixtureAdapter({ latencyMs: 0 });

function recorder(answer: Record<string, unknown> = {}, status: Record<string, number> = {}) {
  const calls: { method: string; path: string; query?: string; json?: unknown }[] = [];
  const api = createHappyViewAdapter({
    send: async ({ method, path, query, json }: AdminRequest) => {
      calls.push({ method, path, query: query?.toString() || undefined, json });
      const key = `${method} ${path}`;
      const body = answer[key];
      const code = status[key] ?? (body === undefined ? 204 : 200);
      return new Response(body === undefined ? null : JSON.stringify(body), { status: code });
    },
    ruleEdits: true,
    extrasTimeoutMs: 50,
  });
  return { api, calls };
}

describe("list sort and filters", () => {
  type Row = { name: string; n?: number; at?: string; kind: string };
  const rows: Row[] = [
    { name: "b", n: 5, at: "2026-11-02T10:00:00Z", kind: "x" },
    { name: "a", n: 50, at: "2026-11-20T10:00:00Z", kind: "y" },
    { name: "c", kind: "x" },
  ];
  const sorts = [
    { id: "name", label: "Name", get: (r: Row) => r.name },
    { id: "n", label: "N", get: (r: Row) => r.n },
  ];
  const filters = [
    { kind: "choice" as const, id: "kind", label: "Kind", options: [], get: (r: Row) => r.kind },
    { kind: "numbers" as const, id: "n", label: "N", get: (r: Row) => r.n },
    { kind: "dates" as const, id: "at", label: "At", get: (r: Row) => r.at },
  ];
  const state = (over: Partial<ListState>): ListState => ({ sort: "name", descending: false, filters: {}, ...over });

  test("sorts on the chosen field either way, missing values last", () => {
    expect(applyList(rows, state({ sort: "n" }), sorts, filters, (a, b) => a.name.localeCompare(b.name)).map((r) => r.name)).toEqual(["b", "a", "c"]);
    expect(applyList(rows, state({ sort: "n", descending: true }), sorts, filters, (a, b) => a.name.localeCompare(b.name)).map((r) => r.name)).toEqual(["a", "b", "c"]);
  });

  test("ranges are inclusive and an item without the value doesn't pass a set range", () => {
    expect(applyList(rows, state({ filters: { n: { min: "5", max: "10" } } }), sorts, filters, () => 0).map((r) => r.name)).toEqual(["b"]);
    expect(applyList(rows, state({ filters: { at: { from: "2026-11-20" } } }), sorts, filters, () => 0).map((r) => r.name)).toEqual(["a"]);
    expect(passes(rows[2]!, filters[1]!, { min: "1" })).toBe(false);
    expect(applyList(rows, state({ filters: { kind: { choice: "x" } } }), sorts, filters, () => 0).map((r) => r.name)).toEqual(["b", "c"]);
  });
});

describe("publishing rules", () => {
  test("patterns follow HappyView's rules", () => {
    expect(patternProblem("")).toBe("Enter a pattern.");
    expect(patternProblem("*")).toBeNull();
    expect(patternProblem("com.example.*")).toBeNull();
    expect(patternProblem(".*")).toBe("Add a name before .*");
    expect(patternProblem("com.*.x")).toContain("trailing");
    expect(patternProblem("com..x")).toBe("A segment is empty.");
    expect(patternProblem("com.ex_ample.x")).toContain("ex_ample");
    expect(patternProblem("com.example")).toContain("three segments");
    expect(covers("com.example.*", "com.example.post")).toBe(true);
    expect(covers("com.example.*", "com.examples.post")).toBe(false);
  });

  test("a prefix matches whatever the authority's case, and an exact pattern only its own case, as HappyView matches them", () => {
    expect(covers("COM.Example.*", "com.example.post")).toBe(true);
    expect(covers("com.example.*", "COM.EXAMPLE.post")).toBe(true);
    expect(covers("com.example.Post", "com.example.post")).toBe(false);
  });

  test("a rule that can't be changed says why: the permission, or the release", () => {
    expect(ruleLocked({ patchRequests: true })).toBe("Changing a rule needs the lexicons:publish permission.");
    expect(ruleLocked({ patchRequests: false })).toBe("Changing a rule needs a newer HappyView release.");
  });

  test("a new pattern says what it matches, and what a more specific rule already takes", () => {
    const nsids = ["com.example.post", "com.example.like", "com.example.feed.item", "org.other.thing"];
    expect(coverageText(coverageOf("*", ["com.example.*"], nsids))).toBe("Matches 4 lexicons. 3 of them follow a more specific rule.");
    expect(coverageText(coverageOf("com.example.*", ["*", "com.example.feed.*"], nsids))).toBe("Matches 3 lexicons. 1 of them follows a more specific rule.");
    expect(coverageText(coverageOf("com.example.post", ["com.example.*"], nsids))).toBe("Matches 1 lexicon.");
    expect(coverageText(coverageOf("net.none.*", [], nsids))).toBe("Matches no lexicons.");
  });

  test("records left by deleted lexicons are listed and unpublished", async () => {
    const { api, calls } = recorder({
      "GET /admin/lexicon-publishing": {
        targets: [{ kind: "instance", linked_repo_id: null, did: "did:plc:a", handle: null, available: true, unavailable_reason: null, can_unpublish: false }],
        rules: [],
        orphans: [{ nsid: "a.b.gone", did: "did:plc:a" }, { nsid: "a.b.never", did: null }],
      },
    });
    expect((await api.listPublishTargets())[0]!.canUnpublish).toBe(false);
    expect(await api.listOrphanedPublications()).toEqual([{ nsid: "a.b.gone", did: "did:plc:a" }]);
    await api.unpublishLexicon("a.b.gone");
    expect(calls.at(-1)).toEqual({ method: "POST", path: "/admin/lexicon-publishing/unpublish", json: { nsid: "a.b.gone" } });
    const f = fixtures();
    const [first] = await f.listOrphanedPublications();
    await f.unpublishLexicon(first!.nsid);
    expect(await f.listOrphanedPublications()).toEqual([]);
  });

  test("the adapter's bodies: auto-publish defaults off; edit is a PATCH; delete", async () => {
    const { api, calls } = recorder();
    await api.createPublishingRule({ pattern: "*", targetKind: "instance" });
    await api.createPublishingRule({ pattern: "a.b.*", targetKind: "linked_repo", linkedRepoId: "lr-1", autoPublish: true });
    await api.updatePublishingRule("r1", { autoPublish: false });
    await api.deletePublishingRule("r1");
    expect(calls).toEqual([
      { method: "POST", path: "/admin/lexicon-publishing/rules", json: { pattern: "*", target_kind: "instance", auto_publish: false } },
      { method: "POST", path: "/admin/lexicon-publishing/rules", json: { pattern: "a.b.*", target_kind: "linked_repo", linked_repo_id: "lr-1", auto_publish: true } },
      { method: "PATCH", path: "/admin/lexicon-publishing/rules/r1", json: { auto_publish: false } },
      { method: "DELETE", path: "/admin/lexicon-publishing/rules/r1", json: undefined },
    ]);
  });

  test("fixtures: a rule is added, retargeted and deleted", async () => {
    const api = fixtures();
    await api.createPublishingRule({ pattern: "games.gamesgamesgamesgames.game", targetKind: "linked_repo", linkedRepoId: "lr-1" });
    await expect(api.createPublishingRule({ pattern: "*", targetKind: "instance" })).rejects.toMatchObject({ status: 409 });
    const rule = (await api.listPublishingRules()).find((r) => r.pattern === "games.gamesgamesgamesgames.game")!;
    expect(rule.autoPublish).toBe(false);
    await api.deletePublishingRule(rule.id);
  });
});

describe("network lexicons", () => {
  test("indexing re-follows (never re-uploads), and token cost is refused", async () => {
    const { api, calls } = recorder({ "GET /admin/lexicons/app.bsky.actor.profile": { id: "app.bsky.actor.profile", layer: "network", lexicon_json: {}, revision: 1 } });
    await api.updateLexiconSettings("app.bsky.actor.profile", { indexed: false });
    expect(calls.at(-1)).toEqual({ method: "POST", path: "/admin/network-lexicons", json: { nsid: "app.bsky.actor.profile", indexed: false, backfill: false } });
    await expect(api.updateLexiconSettings("app.bsky.actor.profile", { tokenCost: 2 })).rejects.toMatchObject({ kind: "invalid" });
  });

  test("a project lexicon's refusal names its file", async () => {
    const { api } = recorder({ "GET /admin/lexicons/a.b.c": { id: "a.b.c", layer: "project", path: "src/lexicons/c.json", lexicon_json: {}, revision: 1 } });
    await expect(api.updateLexiconSettings("a.b.c", { indexed: false })).rejects.toThrow("src/lexicons/c.json");
  });

  test("removing can take its records too, as a job", async () => {
    const { api, calls } = recorder({ "DELETE /admin/network-lexicons/a.b.c": { job_id: "j1", collection: "a.b.c" } });
    expect(await api.deleteLexicon("a.b.c", "network", { deleteRecords: true })).toEqual({ jobId: "j1" });
    expect(calls[0]).toMatchObject({ method: "DELETE", path: "/admin/network-lexicons/a.b.c", query: "delete_records=true" });
  });
});

describe("XRPC proxy", () => {
  test("patterns check and split as pasted", () => {
    expect(proxyPatternProblem("com.example.*")).toBeNull();
    expect(proxyPatternProblem("com.*.x")).toContain("trailing");
    expect(proxyPatternProblem("com.*")).toContain("two segments");
    expect(proxyPatternProblem("com.example")).toContain("three segments");
    expect(splitPatterns("a.b.*, c.d.e; f.g")).toEqual(["a.b.*", "c.d.e", "f.g"]);
  });

  test("the PUT carries routing and the patterns, whatever the mode", async () => {
    const { api, calls } = recorder();
    await api.setXrpcProxy({ mode: "open", nsids: ["a.b.*"], routing: "serviceproxy" });
    await api.setXrpcProxy({ mode: "allowlist", nsids: ["a.b.*"], routing: "authority" });
    expect(calls.map((c) => c.json)).toEqual([
      { mode: "open", nsids: ["a.b.*"], routing: "serviceproxy" },
      { mode: "allowlist", nsids: ["a.b.*"], routing: "authority" },
    ]);
  });

  test("saving open or disabled keeps the stored patterns, and a list mode sends the edited ones", () => {
    const stored = { mode: "allowlist", nsids: ["com.example.*", "app.bsky.feed.getFeed"], routing: "authority" };
    expect(proxyToSave({ mode: "open", nsids: [], routing: "authority" }, stored).nsids).toEqual(stored.nsids);
    expect(proxyToSave({ mode: "disabled", nsids: ["half.typed"], routing: "serviceproxy" }, stored)).toEqual({ mode: "disabled", nsids: stored.nsids, routing: "serviceproxy" });
    expect(proxyToSave({ mode: "blocklist", nsids: ["com.example.*"], routing: "authority" }, stored).nsids).toEqual(["com.example.*"]);
    expect(proxyToSave({ mode: "allowlist", nsids: [], routing: "authority" }, stored).nsids).toEqual([]);
  });
});

describe("permissions", () => {
  const catalog = ["records:read", "records:delete", "records:delete-collection", "lexicons:read", "lexicons:create"].map((key) => ({ key, name: key, description: "", category: key.split(":")[0]! }));

  test("linked permissions stay consistent", () => {
    let set = togglePermission(new Set(), "records:delete-collection", true, catalog);
    expect([...set].sort()).toEqual(["records:delete", "records:delete-collection", "records:read"]);
    set = togglePermission(set, "records:delete", false, catalog);
    expect([...set]).toEqual(["records:read"]);
    set = togglePermission(togglePermission(set, "records:delete", true, catalog), "records:read", false, catalog);
    expect([...set]).toEqual([]);
  });

  test("search needs every word; the diff counts both ways", () => {
    expect(matchesSearch(catalog[1]!, "records delete")).toBe(true);
    expect(matchesSearch(catalog[1]!, "records lexicons")).toBe(false);
    expect(permissionDiff(["a", "b"], new Set(["b", "c"]))).toEqual({ added: ["c"], removed: ["a"] });
  });

  test("team: add from a template (none is Viewer), change by grant and revoke, remove", async () => {
    const { api, calls } = recorder();
    await api.addTeamMember("did:plc:a");
    await api.updateTeamPermissions("u2", { grant: ["x:read"], revoke: [] });
    await api.removeTeamMember("u2");
    expect(calls).toEqual([
      { method: "POST", path: "/admin/users", json: { did: "did:plc:a" } },
      { method: "PATCH", path: "/admin/users/u2/permissions", json: { grant: ["x:read"] } },
      { method: "DELETE", path: "/admin/users/u2", json: undefined },
    ]);
    const f = fixtures();
    await f.addTeamMember("did:plc:new");
    expect((await f.listTeam()).find((m) => m.did === "did:plc:new")!.permissions).toContain("records:read");
    await expect(f.updateTeamPermissions("u1", { grant: [], revoke: ["x"] })).rejects.toMatchObject({ status: 403 });
  });
});

describe("plugins", () => {
  test("attention, risk order, new capabilities and URL checks", () => {
    const p = toInstalled({
      id: "x",
      name: "X",
      version: "1",
      plugin_type: "auth",
      required_secrets: [{ key: "K", name: "K", description: null }],
      secrets_configured: false,
      update_available: true,
      latest_version: "2",
      latest_version_installable: true,
      registry: { did: "d", name: "x", channel: "latest", installed_state: "retired", installed_reason: null, channel_state: "active", unresolved: false },
      capabilities: { declared: [{ name: "log", risk: "low", description: "" }, { name: "net", risk: "critical", description: "" }] },
    });
    expect(attention(p)).toEqual(["Retired version", "Needs configuration", "Update available"]);
    expect(capabilitiesByRisk(p.capabilities).map((c) => c.name)).toEqual(["net", "log"]);
    expect(newCapabilities({ declared: [], requiredByImports: [], undeclared: [] }, p.capabilities).length).toBe(2);
    expect(manifestUrlProblem("ftp://x")).not.toBeNull();
    expect(manifestUrlProblem("https://x.example/manifest.json")).toBeNull();
    expect(originBody({ registry: { did: "d", name: "n", channel: "beta", expectedVersion: "2" } })).toEqual({ registry: { did: "d", name: "n", channel: "beta", expected_version: "2" } });
  });

  test("remove names its dependents on a 409, and force removes them", async () => {
    const { api, calls } = recorder({ "DELETE /admin/plugins/lua": { error: "has dependents", dependents: ["a", "b"] } }, { "DELETE /admin/plugins/lua": 409 });
    await expect(api.removePlugin("lua")).rejects.toMatchObject({ status: 409, issues: [{ path: "a" }, { path: "b" }] });
    const forced = recorder({ "DELETE /admin/plugins/lua": { removed: ["lua", "a", "b"] } });
    expect(await forced.api.removePlugin("lua", { force: true })).toEqual({ removed: ["lua", "a", "b"] });
    expect(forced.calls[0]).toMatchObject({ query: "force=true" });
    expect(calls[0]!.query).toBeUndefined();
  });

  test("install and reload accept every collection, host, and lexicon the plugin declares (parity audit, Dec 23)", async () => {
    const preview = {
      id: "relay", name: "Relay", version: "1.0.0", plugin_type: "library", sha256: "ab",
      capabilities: {
        declared: [
          { name: "record_scripts:named", risk: "high", description: "", collections: ["com.example.post"] },
          { name: "network:request", risk: "medium", description: "", hosts: ["api.example.com"] },
          { name: "log", risk: "low", description: "" },
        ],
      },
      lexicons: [{ id: "com.example.post", lexicon_type: "record", status: "adds", indexes: true, backfills: false }],
    };
    const { api, calls } = recorder({ "POST /admin/plugins/preview": preview, "POST /admin/plugins": { ...preview, lexicons: ["com.example.post"] }, "POST /admin/plugins/relay/reload": preview });
    const read = await api.previewPlugin({ url: "https://example.com/manifest.json" });
    await api.installPlugin({ url: "https://example.com/manifest.json" }, acceptance(read.capabilities, read.lexicons));
    await api.reloadPlugin("relay", { accepted: acceptance(read.capabilities, read.lexicons) });
    const consent = {
      accepted_capabilities: ["record_scripts:named", "network:request", "log"],
      accepted_collections: { "record_scripts:named": ["com.example.post"] },
      accepted_hosts: ["api.example.com"],
      accepted_lexicons: ["com.example.post"],
    };
    expect(calls[1]!.json).toMatchObject({ url: "https://example.com/manifest.json", ...consent });
    expect(calls[2]!.json).toEqual(consent);
  });

  test("install and reload name the preview they were made from, when HappyView answers one", async () => {
    const preview = { id: "relay", name: "Relay", version: "1.0.0", plugin_type: "library", sha256: "ab", preview_digest: "d1" };
    const { api, calls } = recorder({ "POST /admin/plugins/preview": preview, "POST /admin/plugins": preview, "POST /admin/plugins/relay/reload": preview });
    const read = await api.previewPlugin({ url: "https://example.com/manifest.json" });
    expect(read.previewDigest).toBe("d1");
    await api.installPlugin({ url: "https://example.com/manifest.json" }, acceptance(read.capabilities, read.lexicons), read.previewDigest);
    await api.reloadPlugin("relay", { accepted: acceptance(read.capabilities, read.lexicons), previewDigest: read.previewDigest });
    expect(calls[1]!.json).toMatchObject({ preview_digest: "d1" });
    expect(calls[2]!.json).toMatchObject({ preview_digest: "d1" });

    const older = recorder({ "POST /admin/plugins/preview": { ...preview, preview_digest: undefined }, "POST /admin/plugins": preview });
    const unpinned = await older.api.previewPlugin({ url: "https://example.com/manifest.json" });
    expect(unpinned.previewDigest).toBeNull();
    await older.api.installPlugin({ url: "https://example.com/manifest.json" }, acceptance(unpinned.capabilities, unpinned.lexicons), unpinned.previewDigest);
    expect(older.calls[1]!.json).not.toHaveProperty("preview_digest");
  });

  test("a capability whose script covers a new collection asks again, for that collection only", () => {
    const covering = (...collections: string[]) => ({ declared: [{ name: "record_scripts:named", risk: "high", description: "", collections }], requiredByImports: [], undeclared: [] });
    expect(newCapabilities(covering("a.b.c"), covering("a.b.c"))).toEqual([]);
    expect(newCapabilities(covering("a.b.c"), covering("a.b.c", "d.e.f")).map((c) => c.collections)).toEqual([["d.e.f"]]);
  });

  test("remove says what becomes of each lexicon, and names the ones still undecided (parity audit, Dec 23)", async () => {
    const refused = recorder({ "DELETE /admin/plugins/steam": { error: "say whether to keep or remove", lexicons: ["com.a.one", "com.a.two"] } }, { "DELETE /admin/plugins/steam": 409 });
    await expect(refused.api.removePlugin("steam")).rejects.toMatchObject({ code: "LexiconsUndecided", issues: [{ path: "com.a.one" }, { path: "com.a.two" }] });
    const { api, calls } = recorder();
    await api.removePlugin("steam", { force: true, lexicons: { "com.a.one": "keep", "com.a.two": "remove", "com.a.three": "keep" } });
    expect(new URLSearchParams(calls[0]!.query)).toEqual(new URLSearchParams({ force: "true", keep_lexicons: "com.a.one,com.a.three", remove_lexicons: "com.a.two" }));
  });

  test("fixtures: a plugin that installed a lexicon comes out once each is kept or removed", async () => {
    const api = fixtures();
    await expect(api.removePlugin("steam")).rejects.toMatchObject({ code: "LexiconsUndecided", issues: [{ path: "com.example.steam.game" }] });
    expect(await api.removePlugin("steam", { lexicons: { "com.example.steam.game": "keep" } })).toEqual({ removed: ["steam"] });
  });

  test("fixtures: preview, install with accepted capabilities, secrets masked", async () => {
    const api = fixtures();
    const preview = await api.previewPlugin({ registry: { did: "did:plc:mo7vq4jbioxwafy5zkcc3eux", name: "meilisearch" } });
    const made = await api.installPlugin({ registry: { did: "did:plc:mo7vq4jbioxwafy5zkcc3eux", name: "meilisearch", expectedVersion: preview.version } }, acceptance(preview.capabilities, preview.lexicons));
    expect(made.id).toBe("meilisearch");
    expect(await api.getPluginSecrets("steam")).toEqual({ STEAM_API_KEY: "" });
    await api.setPluginSecrets("steam", { STEAM_API_KEY: "k" });
    expect(await api.getPluginSecrets("steam")).toEqual({ STEAM_API_KEY: "********" });
  });
});

describe("review 4 fixes", () => {
  test("reload needs the plugin's capabilities, as HappyView does", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    await expect(api.reloadPlugin("steam")).rejects.toMatchObject({ status: 400 });
    const steam = (await api.listPlugins()).plugins.find((p) => p.id === "steam")!;
    await expect(api.reloadPlugin("steam", { accepted: acceptance(steam.capabilities, steam.shippedLexicons) })).resolves.toMatchObject({ id: "steam" });
  });

  test("allowed hosts are the instance's list, not the manifest's", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    expect((await api.listPlugins()).plugins.find((p) => p.id === "steam")!.allowedHosts).toEqual([]);
    expect(await api.getPluginAllowedHosts("steam")).toEqual(["api.steampowered.com"]);
    await api.setPluginAllowedHosts("steam", ["api.steampowered.com", "*.steamcdn.com"]);
    expect(await api.getPluginAllowedHosts("steam")).toEqual(["api.steampowered.com", "*.steamcdn.com"]);
  });

  test("an untouched secret goes back masked; a cleared one goes back empty", async () => {
    const { secretsBody } = await import("./plugins/rules");
    const required = [{ key: "A" }, { key: "B" }];
    expect(secretsBody(required, { A: "********", B: "********" }, { B: "new" })).toEqual({ A: "********", B: "new" });
    expect(secretsBody(required, { A: "********", B: "" }, { A: "" })).toEqual({ A: "", B: "" });
  });

  test("linked permissions don't move keys the viewer can't grant", () => {
    const catalog = ["records:read", "records:delete"].map((key) => ({ key, name: key, description: "", category: "records" }));
    const held = (k: string) => k !== "records:read";
    expect([...togglePermission(new Set(), "records:delete", true, catalog, held)]).toEqual(["records:delete"]);
    expect([...togglePermission(new Set(["records:read", "records:delete"]), "records:read", false, catalog, (k) => k === "records:read")]).toEqual(["records:delete"]);
  });
});

describe("space consent (HAP-547 S6)", () => {
  test("an instance that can't offer consent says why", async () => {
    const { api } = recorder({ "POST /admin/api-clients": { error: "SpaceConsentUnavailable" } }, { "POST /admin/api-clients": 403 });
    await expect(api.createApiClient({ name: "n", type: "public", clientIdUrl: "https://a/m.json", clientUri: "https://a", redirectUris: ["https://a/cb"], requireSpaceConsent: true })).rejects.toMatchObject({
      kind: "invalid",
      message: expect.stringContaining("public URL without a port"),
    });
  });
});
