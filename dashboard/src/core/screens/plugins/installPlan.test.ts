import { describe, expect, test } from "bun:test";
import type { CataloguePlugin, PluginRelease } from "../../data/plugins";
import { installPlan } from "./rules";

const release = (version: string, day: number): PluginRelease => ({ version, publishedAt: new Date(Date.UTC(2026, 10, day)).toISOString(), notes: null, state: "active", reason: null, installable: true });
const project = {
  channels: { latest: { version: "1.2.0", state: "active", installable: true }, beta: { version: "1.3.0-beta.1", state: "active", installable: true } },
  releases: [release("1.2.0", 20), release("1.1.0", 10), release("1.3.0-beta.1", 25), release("1.3.0-beta.0", 22)],
} as unknown as CataloguePlugin;

describe("what an install will be (review, Dec 3)", () => {
  test("a channel's current version installs on that channel; it isn't pinned", () => {
    expect(installPlan(project, "latest", "1.3.0-beta.1")).toMatchObject({ pinned: false, channel: "beta" });
    expect(installPlan(project, "latest")).toMatchObject({ pinned: false, channel: "latest" });
  });
  test("only a version no channel points at pins, and only those are offered as older", () => {
    expect(installPlan(project, "latest", "1.1.0")).toMatchObject({ pinned: true, version: "1.1.0" });
    expect(installPlan(project, "latest").older.map((r) => r.version)).toEqual(["1.1.0", "1.3.0-beta.0"]);
  });
});

test("two channels on one version: the default channel wins", () => {
  const same = { ...project, channels: { latest: { version: "1.2.0", state: "active", installable: true }, beta: { version: "1.2.0", state: "active", installable: true } } } as unknown as CataloguePlugin;
  expect(installPlan(same, "latest", "1.2.0").channel).toBe("latest");
});
