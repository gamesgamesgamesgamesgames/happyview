import { describe, expect, test } from "bun:test";
import { createFixtureAdapter } from "../data/fixtures";
import { atCap, overRetention } from "./errors";

const action = { url: "https://happyproto.at/pricing", label: "Upgrade plan" };

describe("plan limits", () => {
  test("the link shows where a value already sits at or above a known cap", () => {
    expect(atCap({ limit: "api_clients", max: 3, action }, 3)).toBe(true);
    expect(atCap({ limit: "api_clients", max: 3, action }, 2)).toBe(false);
    expect(atCap(undefined, 99)).toBe(false);
    const retention = { limit: "log_retention_days", max: 3, action };
    // test4's case: 28 days kept on a 3-day plan.
    expect(overRetention("backfill_retention_days", "28", retention)).toBe(true);
    expect(overRetention("event_log_retention_days", "0", retention)).toBe(true);
    expect(overRetention("backfill_retention_days", "3", retention)).toBe(false);
    expect(overRetention("jetstream_seq", "28", retention)).toBe(false);
    expect(overRetention("backfill_retention_days", "28", undefined)).toBe(false);
  });

  test("the fixture project refuses retention over its Small plan's cap, with the link", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    expect(api.knownPlanLimit("log_retention_days")).toBeUndefined();
    await expect(api.setSetting("backfill_retention_days", "29")).rejects.toMatchObject({ code: "LimitReached", planLimit: { max: 3, action } });
    expect(api.knownPlanLimit("log_retention_days")?.max).toBe(3);
    await api.setSetting("backfill_retention_days", "3");
  });
});
