import { describe, expect, test } from "bun:test";
import { channelOfVersion, releasesByChannel, type PluginRelease } from "./plugins";

const release = (version: string, day: number): PluginRelease => ({ version, publishedAt: new Date(Date.UTC(2026, 10, day)).toISOString(), notes: null, state: "active", reason: null, installable: true });

describe("a plugin's versions by channel (Trezy, Dec 3)", () => {
  test("a release's channel is its pre-release tag, or latest", () => {
    expect(channelOfVersion("1.0.0-beta.2")).toBe("beta");
    expect(channelOfVersion("1.0.0-alpha.10")).toBe("alpha");
    expect(channelOfVersion("1.2.0")).toBe("latest");
  });

  test("latest first, then the project's channels, newest first within each", () => {
    const groups = releasesByChannel({
      channels: { beta: { version: "1.0.0-beta.1", state: "active", installable: true }, alpha: { version: "1.0.0-alpha.7", state: "active", installable: true } },
      releases: [release("1.0.0-alpha.6", 2), release("1.0.0-beta.1", 12), release("1.0.0-alpha.7", 30), release("0.9.0", 1), release("1.0.0-alpha.5", 1)],
    });
    expect(groups.map((g) => [g.channel, g.current, g.releases.map((r) => r.version)])).toEqual([
      ["latest", undefined, ["0.9.0"]],
      ["beta", "1.0.0-beta.1", ["1.0.0-beta.1"]],
      ["alpha", "1.0.0-alpha.7", ["1.0.0-alpha.7", "1.0.0-alpha.6", "1.0.0-alpha.5"]],
    ]);
  });
});
