import { afterEach, describe, expect, jest, test } from "bun:test";
import type { AdminApi } from "../../data/api";
import { createFixtureAdapter } from "../../data/fixtures";
import type { CoreInstance } from "../../shell/instance";
import { withDom } from "../../testing/dom";
import { jetstreamPanel } from "./jetstreamPanel";

withDom();
afterEach(() => jest.useRealTimers());

const flush = async () => {
  for (let i = 0; i < 5; i++) await Promise.resolve();
};

describe("the Jetstream panel", () => {
  test("a failed read stops the reads and says so", async () => {
    const status = await createFixtureAdapter({ latencyMs: 0 }).getJetstreamStatus();
    jest.useFakeTimers();
    let reads = 0;
    const api = {
      getJetstreamStatus: () => (++reads === 1 ? Promise.resolve(status) : Promise.reject(new Error("The instance didn't answer."))),
    } as unknown as AdminApi;
    const panel = document.createElement("div");
    const control = new AbortController();
    jetstreamPanel(panel, { api } as CoreInstance, control.signal);
    await flush();
    jest.advanceTimersByTime(5000);
    await flush();
    expect(reads).toBe(2);
    expect(panel.querySelector(".hv-stale")?.textContent).toContain("The instance didn't answer.");
    jest.advanceTimersByTime(15000);
    await flush();
    expect(reads).toBe(2);
    control.abort();
  });
});
