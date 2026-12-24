import { describe, expect, test } from "bun:test";
import { AdminApiError } from "../data/api";
import { createFixtureAdapter } from "../data/fixtures";
import { attention, capabilityHosts, disposalQuery, hostChange, toInstalled, type Acceptance, type InstalledPlugin, type PluginPreview } from "../data/plugins";
import { isConsentRefusal, reloadInstalled, reloadPreviewed } from "../data/pluginReload";
import { withDom } from "../testing/dom";
import { capabilityList, permissionChange } from "./plugins/parts";

withDom();

const report = (...names: string[]) => ({
  declared: names.map((name) => ({ name, risk: "medium", description: `${name} does things.` })),
  requiredByImports: [],
  undeclared: [],
});

describe("the hosts a plugin will reach, in its consent", () => {
  test("network:request lists the manifest's hosts", () => {
    expect(capabilityHosts("network:request", ["api.example.com", "*.cdn.example.com"])).toBe("Hosts: api.example.com, *.cdn.example.com");
    expect(capabilityHosts("network:request", [])).toBeNull();
  });

  test("network:request:defined never shows the manifest's hosts, which HappyView ignores for it", () => {
    expect(capabilityHosts("network:request:defined", ["api.steampowered.com"])).toBeNull();
    expect(capabilityHosts("network:request:defined", [])).toBeNull();
  });

  test("a change of network:request hosts is a change, either way", () => {
    const was = { allowedHosts: ["a.example.com", "b.example.com"], capabilities: report("network:request") };
    expect(hostChange(was, { allowedHosts: ["b.example.com", "a.example.com"], capabilities: report("network:request") })).toBeNull();
    expect(hostChange(was, { allowedHosts: ["a.example.com", "c.example.com"], capabilities: report("network:request") })).toEqual({ added: ["c.example.com"], removed: ["b.example.com"] });
    expect(hostChange(was, { allowedHosts: [], capabilities: report("network:request") })).toEqual({ added: [], removed: ["a.example.com", "b.example.com"] });
  });

  test("only network:request's hosts count: :defined ignores the manifest's, and a new network:request shows as a new permission", () => {
    expect(hostChange({ allowedHosts: [], capabilities: report("network:request:defined") }, { allowedHosts: ["x.example.com"], capabilities: report("network:request:defined") })).toBeNull();
    expect(hostChange({ allowedHosts: [], capabilities: report("log") }, { allowedHosts: ["x.example.com"], capabilities: report("network:request") })).toBeNull();
  });

  test("other capabilities name no hosts", () => {
    expect(capabilityHosts("records:read", ["api.example.com"])).toBeNull();
    expect(capabilityHosts("network:request:unrestricted", ["api.example.com"])).toBeNull();
  });

  test("show under their permission when the list is given, and not otherwise", () => {
    const caps = report("network:request", "log");
    const consent = capabilityList(caps, { allowedHosts: ["hooks.example.com"] }).outerHTML;
    expect(consent).toContain("Hosts: hooks.example.com");
    expect(consent.indexOf("network:request")).toBeLessThan(consent.indexOf("Hosts: hooks.example.com"));
    expect(capabilityList(caps).outerHTML).not.toContain("Hosts:");
  });
});

describe("reloading a plugin", () => {
  const plugin = async (id: string): Promise<InstalledPlugin> => {
    const api = createFixtureAdapter();
    return (await api.listPlugins()).plugins.find((p) => p.id === id)!;
  };

  test("a registry plugin reloads with what it holds", async () => {
    const api = createFixtureAdapter();
    const steam = (await api.listPlugins()).plugins.find((p) => p.id === "steam")!;
    const outcome = await reloadInstalled(api, steam);
    expect(outcome.kind).toBe("reloaded");
  });

  test("a URL plugin whose manifest asks for more needs consent first, with its hosts", async () => {
    const api = createFixtureAdapter();
    const relay = (await api.listPlugins()).plugins.find((p) => p.id === "webhook-relay")!;
    const outcome = await reloadInstalled(api, relay);
    if (outcome.kind !== "consent") throw new Error("expected a consent");
    expect(outcome.added.map((c) => c.name).sort()).toEqual(["network:request", "records:read"]);
    expect(outcome.preview.allowedHosts).toEqual(["hooks.example.com", "*.hooks.example.net"]);
    // Nothing reloaded yet.
    expect((await api.listPlugins()).plugins.find((p) => p.id === "webhook-relay")!.version).toBe("0.3.0");
    const reloaded = await reloadPreviewed(api, relay.id, outcome.preview);
    expect(reloaded.version).toBe("0.4.0");
    expect(reloaded.allowedHosts).toEqual(["hooks.example.com", "*.hooks.example.net"]);
  });

  const previewOf = (p: InstalledPlugin, over: Partial<PluginPreview> = {}): PluginPreview => ({
    id: p.id, name: p.name, version: p.version, description: p.description, type: p.type, namespace: p.namespace,
    requiredSecrets: [], dependencies: [], allowedHosts: p.allowedHosts, capabilities: p.capabilities, lexicons: [], sha256: "00", previewDigest: null, ...over,
  });

  test("a registry plugin's refusal is passed on as it came", async () => {
    const refusal = new AdminApiError("invalid", "capability consent missing: kv:write", { status: 400 });
    const registryPlugin = { ...(await plugin("steam")), url: null };
    const refusing = { reloadPlugin: () => Promise.reject(refusal), previewPlugin: () => Promise.reject(new Error("not called")) };
    await expect(reloadInstalled(refusing, registryPlugin)).rejects.toBe(refusal);
  });

  test("a URL plugin is previewed first; an unchanged manifest reloads without asking", async () => {
    const relay = await plugin("webhook-relay");
    const calls: string[] = [];
    const api = {
      previewPlugin: () => (calls.push("preview"), Promise.resolve(previewOf(relay))),
      reloadPlugin: (_id: string, input: { accepted?: Acceptance } = {}) => (calls.push(`reload ${input.accepted?.capabilities.join(",")}`), Promise.resolve(relay)),
    };
    expect((await reloadInstalled(api, relay)).kind).toBe("reloaded");
    expect(calls).toEqual(["preview", "reload log"]);
  });

  test("a URL plugin whose network:request hosts changed asks first, even with no new permission", async () => {
    const relay = { ...(await plugin("webhook-relay")), allowedHosts: ["hooks.example.com"], capabilities: report("network:request") };
    let reloaded = false;
    const api = {
      previewPlugin: () => Promise.resolve(previewOf(relay, { allowedHosts: ["hooks.example.com", "relay.example.net"] })),
      reloadPlugin: () => ((reloaded = true), Promise.resolve(relay)),
    };
    const outcome = await reloadInstalled(api, relay);
    if (outcome.kind !== "consent") throw new Error("expected a consent");
    expect(outcome.added).toEqual([]);
    expect(outcome.hosts).toEqual({ added: ["relay.example.net"], removed: [] });
    expect(reloaded).toBe(false);
  });

  test("a manifest that changed again after the preview says so readably", async () => {
    const relay = await plugin("webhook-relay");
    const api = {
      previewPlugin: () => Promise.resolve(previewOf(relay)),
      reloadPlugin: () => Promise.reject(new AdminApiError("invalid", "capability consent missing: kv:write", { status: 400 })),
    };
    await expect(reloadPreviewed(api, relay.id, previewOf(relay))).rejects.toThrow("Its manifest changed again since it was read. Reload again to see what it asks for now.");
    const other = new AdminApiError("unavailable", "manifest unreachable", { status: 502 });
    await expect(reloadPreviewed({ ...api, reloadPlugin: () => Promise.reject(other) }, relay.id, previewOf(relay))).rejects.toBe(other);
  });

  test("only HappyView's consent refusal counts as one", () => {
    expect(isConsentRefusal(new AdminApiError("invalid", "capability consent missing: log", { status: 400 }))).toBe(true);
    expect(isConsentRefusal(new AdminApiError("invalid", "capability consent missing: log", { status: 409 }))).toBe(false);
    expect(isConsentRefusal(new Error("capability consent missing: log"))).toBe(false);
  });
});

describe("what a plugin needs from its operator", () => {
  const base = async (id: string) => (await createFixtureAdapter().listPlugins()).plugins.find((p) => p.id === id)!;

  test("one that didn't load says so first, and a manifest asking more than was accepted asks for consent", async () => {
    expect(attention(await base("moderation-queue"))).toEqual(["Not loaded"]);
    expect(attention(await base("webhook-relay"))).toEqual(["Update needs consent"]);
    expect(attention({ ...(await base("moderation-queue")), loaded: true })).toEqual(["Update needs consent"]);
  });

  test("HappyView's plugin states map across, and an older release's absent fields read as loaded with nothing pending", () => {
    const wire = { id: "p", name: "P", version: "1.0.0", plugin_type: "library" };
    expect(toInstalled(wire)).toMatchObject({ loaded: true, beyondConsent: [], recordScripts: [], sha256: null, iconUrl: null });
    expect(toInstalled({ ...wire, loaded: false, beyond_consent: ["kv:write"], record_scripts: ["a.b.c"], sha256: "ab" })).toMatchObject({ loaded: false, beyondConsent: ["kv:write"], recordScripts: ["a.b.c"], sha256: "ab" });
  });

  test("a reload whose manifest now ships another lexicon asks first, naming only the new one", async () => {
    const modq = await base("moderation-queue");
    const api = createFixtureAdapter();
    const outcome = await reloadInstalled(api, modq);
    if (outcome.kind !== "consent") throw new Error("expected a consent");
    expect(outcome.added.map((c) => c.name)).toEqual(["network:request"]);
    expect(outcome.lexicons.map((l) => l.id)).toEqual(["com.example.modq.decision"]);
    const reloaded = await reloadPreviewed(api, modq.id, outcome.preview);
    expect(reloaded).toMatchObject({ loaded: true, beyondConsent: [], lexicons: ["com.example.modq.decision"] });
    const lexiconOnly = { reloadPlugin: () => Promise.reject(new Error("not called")), previewPlugin: () => Promise.resolve({ ...outcome.preview, capabilities: modq.capabilities, allowedHosts: [] }) };
    const again = await reloadInstalled(lexiconOnly, modq);
    expect(again.kind === "consent" && again.added.length === 0 && again.lexicons.length === 1).toBe(true);
  });

  test("the consent lists the new lexicons and a capability's collections", () => {
    const fragment = permissionChange({
      added: [{ name: "record_scripts:named", risk: "high", description: "Runs on record events.", collections: ["app.bsky.feed.post"] }],
      hosts: null,
      lexicons: [{ id: "com.example.modq.decision", type: "record", status: "adds", indexes: true, backfills: false }],
      allowedHosts: [],
      consent: false,
      onConsent: () => {},
    });
    const holder = document.createElement("div");
    holder.append(fragment);
    expect(holder.textContent).toContain("Collections: app.bsky.feed.post");
    expect(holder.textContent).toContain("new lexicons");
    expect(holder.textContent).toContain("com.example.modq.decision");
    expect(holder.textContent).toContain("indexed");
  });
});

describe("lexicons a plugin no longer ships", () => {
  test("keeping or removing one takes it off the list; naming none is refused", async () => {
    const api = createFixtureAdapter();
    await expect(api.releaseDroppedLexicons("atmosphere-search", {})).rejects.toMatchObject({ status: 400 });
    await api.releaseDroppedLexicons("atmosphere-search", { "com.example.search.legacyDoc": "keep" });
    expect((await api.listPlugins()).plugins.find((p) => p.id === "atmosphere-search")!.droppedLexicons).toEqual([]);
  });

  test("the query names each disposal once", () => {
    expect(disposalQuery({ "a.b.c": "keep", "d.e.f": "remove", "g.h.i": "keep" }).toString()).toBe("keep_lexicons=a.b.c%2Cg.h.i&remove_lexicons=d.e.f");
    expect(disposalQuery({}).toString()).toBe("");
  });
});

describe("the fixtures' caller", () => {
  test("is the super user, or the team member named as the viewer", async () => {
    expect(await createFixtureAdapter().getCaller()).toMatchObject({ isSuper: true });
    expect(await createFixtureAdapter({ viewer: "did:plc:fxdanaaaaaaaaaaaaaaaaaaa" }).getCaller()).toEqual({
      did: "did:plc:fxdanaaaaaaaaaaaaaaaaaaa",
      isSuper: false,
      permissions: ["lexicons:read", "lexicons:create", "records:read", "scripts:read", "scripts:manage"],
    });
    await expect(createFixtureAdapter({ viewer: "did:plc:nobody" }).getCaller()).rejects.toMatchObject({ status: 403 });
  });
});
