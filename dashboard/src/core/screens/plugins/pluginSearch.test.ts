import { describe, expect, test } from "bun:test";
import { createFixtureAdapter } from "../../data/fixtures";
import type { CataloguePlugin } from "../../data/plugins";
import { installedFrom, listNames, searchPlugins } from "./rules";

async function sets() {
  const api = createFixtureAdapter({ latencyMs: 0 });
  const [{ plugins }, catalogue] = await Promise.all([api.listPlugins(), api.listPluginCatalogue()]);
  return { plugins, catalogue };
}

const ids = (list: { id: string }[]) => list.map((p) => p.id).sort();

describe("a plugin search, across installed and the registry", () => {
  test("a registry plugin that isn't installed is what an installed search missed", async () => {
    const { plugins, catalogue } = await sets();
    const found = searchPlugins(plugins, catalogue, "meili");
    expect(found.installed).toEqual([]);
    expect(ids(found.registry)).toEqual(["meilisearch"]);
    expect(ids(found.installable)).toEqual(["meilisearch"]);
  });

  test("an installed registry plugin still matches in the registry, but isn't installable", async () => {
    const { plugins, catalogue } = await sets();
    const found = searchPlugins(plugins, catalogue, "  LUA ");
    expect(ids(found.installed)).toEqual(["happyview-lua"]);
    expect(ids(found.registry)).toEqual(["happyview-lua"]);
    expect(found.installable).toEqual([]);
    expect(found.unlisted).toEqual([]);
  });

  test("a plugin installed from a URL is unlisted: the registry search can point back to it", async () => {
    const { plugins, catalogue } = await sets();
    const found = searchPlugins(plugins, catalogue, "webhook");
    expect(found.registry).toEqual([]);
    expect(ids(found.unlisted)).toEqual(["webhook-relay"]);
  });

  test("an installed search matches the namespace and description too", async () => {
    const { plugins, catalogue } = await sets();
    expect(ids(searchPlugins(plugins, catalogue, "relay").installed)).toEqual(["webhook-relay"]);
    expect(ids(searchPlugins(plugins, catalogue, "sign in").installed)).toEqual(["steam"]);
  });

  test("a type narrows both sets, and an empty search finds everything listed", async () => {
    const { plugins, catalogue } = await sets();
    const all = searchPlugins(plugins, catalogue, "");
    expect(all.installed).toHaveLength(plugins.length);
    expect(all.registry).toHaveLength(catalogue.length);
    const libraries = searchPlugins(plugins, catalogue, "", "library");
    expect(ids(libraries.installed)).toEqual(["atmosphere-search", "moderation-queue", "webhook-relay"]);
    expect(ids(libraries.registry)).toEqual(["meilisearch"]);
  });

  test("a retired registry plugin isn't listed", async () => {
    const { plugins, catalogue } = await sets();
    const retired: CataloguePlugin = { ...catalogue[0]!, id: "old-thing", name: "Old thing", lifecycleState: "retired" };
    expect(searchPlugins(plugins, [...catalogue, retired], "old").registry).toEqual([]);
  });

  test("installed means the same publisher's project, not just the same id", async () => {
    const { plugins, catalogue } = await sets();
    const steam = catalogue.find((p) => p.id === "steam")!;
    const isInstalled = installedFrom(plugins);
    expect(isInstalled(steam)).toBe(true);
    expect(isInstalled({ ...steam, publisherDid: "did:plc:someoneelse0000" })).toBe(false);
  });
});

describe("the names a no-result state lists", () => {
  test("up to three, with an Oxford comma, then a count", () => {
    const named = (...names: string[]) => names.map((name) => ({ name }));
    expect(listNames(named("Lua"))).toBe("Lua");
    expect(listNames(named("Lua", "Steam"))).toBe("Lua and Steam");
    expect(listNames(named("Lua", "Steam", "Meilisearch"))).toBe("Lua, Steam, and Meilisearch");
    expect(listNames(named("A", "B", "C", "D", "E"))).toBe("A, B, C, and 2 more");
  });
});
