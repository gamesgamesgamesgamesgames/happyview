import { describe, expect, test } from "bun:test";
import type { AccessGrant } from "../../data/types";
import { withDom } from "../../testing/dom";

withDom();

describe("a grant watch", () => {
  test("a grant that arrives after the page has gone changes nothing", async () => {
    const { grantWatch } = await import("./access");
    let answer: (grant: AccessGrant | null) => void = () => {};
    let changes = 0;
    const control = new AbortController();
    const watch = grantWatch(() => new Promise((done) => (answer = done)), { changed: () => changes++, tick: () => {} }, control.signal);
    control.abort();
    answer({ expiresAt: new Date(Date.now() + 60_000).toISOString() } as AccessGrant);
    await Promise.resolve();
    expect(changes).toBe(0);
    expect(watch.get()).toEqual({ status: "loading" });
  });
});
