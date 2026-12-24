import { describe, expect, test } from "bun:test";
import type { InstalledPlugin } from "../../data/plugins";
import { stuckChannel } from "./rules";

type Registry = NonNullable<InstalledPlugin["registry"]>;
const following = (channel: string | null, channelState: Registry["channelState"], latestInstallable: boolean) => ({
  latestInstallable,
  registry: { did: "did:plc:pub", name: "lua", channel, installedState: "active", installedReason: null, channelState, unresolved: false } satisfies Registry,
});

describe("a channel stuck on a version that can't be installed", () => {
  test("says so, since HappyView offers no update then", () => {
    expect(stuckChannel(following("latest", "retired", false))).toBe(
      "The latest channel points to a version that's retired. Nothing is offered until it moves to one that can be installed.",
    );
    expect(stuckChannel(following("beta", "unavailable", false))).toBe(
      "The beta channel points to a version that isn't available. Nothing is offered until it moves to one that can be installed.",
    );
  });

  test("says nothing for an installable channel, a pinned install, or a URL install", () => {
    expect(stuckChannel(following("latest", "active", true))).toBeNull();
    expect(stuckChannel(following(null, "retired", false))).toBeNull();
    expect(stuckChannel({ latestInstallable: false, registry: null })).toBeNull();
  });
});
