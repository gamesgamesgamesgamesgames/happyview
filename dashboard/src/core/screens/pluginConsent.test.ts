import { describe, expect, test } from "bun:test";
import { AdminApiError } from "../data/api";
import { createFixtureAdapter } from "../data/fixtures";
import { capabilityHosts, hostChange, type Acceptance, type InstalledPlugin, type PluginPreview } from "../data/plugins";
import { isConsentRefusal, reloadInstalled, reloadPreviewed } from "../data/pluginReload";
import { withDom } from "../testing/dom";
import { capabilityList } from "./plugins/parts";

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
    requiredSecrets: [], dependencies: [], allowedHosts: p.allowedHosts, capabilities: p.capabilities, lexicons: [], sha256: "00", ...over,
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
