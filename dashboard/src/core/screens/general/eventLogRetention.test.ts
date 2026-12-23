import { describe, expect, test } from "bun:test";
import { createFixtureAdapter } from "../../data/fixtures";
import { createHappyViewAdapter, type AdminRequest } from "../../data/happyview";
import { overRetention } from "../../dom/errors";
import { arrangeSettings, cappedRetention, KNOWN_SETTINGS, settingProblem } from "./settings";

const KEY = "event_log_retention_days";

describe("event log retention", () => {
  test("is a logging setting, in days, defaulting to HappyView's 30", () => {
    const known = KNOWN_SETTINGS.find((s) => s.key === KEY);
    expect(known).toMatchObject({ group: "logging", label: "Event log retention", kind: "number", byDefault: "30" });
    const logging = arrangeSettings([{ key: KEY, value: "30", source: "env" }]).find((g) => g.group === "logging")!;
    expect(logging.rows.map((r) => r.key)).toEqual(["script_metrics_enabled", "verbose_event_logging", KEY]);
    expect(logging.rows.at(-1)!.setting?.value).toBe("30");
  });

  test("keeps to the DPA's 1 to 30 days", () => {
    expect(KNOWN_SETTINGS.find((s) => s.key === KEY)!.bounds).toEqual({ min: 1, max: 30 });
    expect(settingProblem(KEY, "number", "1")).toBeNull();
    expect(settingProblem(KEY, "number", "30")).toBeNull();
    expect(settingProblem(KEY, "number", "0")).toBe("Use 1 to 30.");
    expect(settingProblem(KEY, "number", "31")).toBe("Use 1 to 30.");
    expect(settingProblem(KEY, "number", "36500")).toBe("Use 1 to 30.");
    expect(settingProblem(KEY, "number", "1.5")).toBe("Use a whole number.");
    expect(settingProblem(KEY, "number", "-1")).toBe("Use a whole number.");
    expect(settingProblem(KEY, "number", "")).not.toBeNull();
    expect(settingProblem("backfill_retention_days", "number", "0")).toBeNull();
  });

  test("shows what the plan's cap really keeps", () => {
    expect(cappedRetention("30", 3)).toBe(3);
    expect(cappedRetention("0", 7)).toBe(7);
    expect(cappedRetention("3", 3)).toBeNull();
    expect(cappedRetention("2", 7)).toBeNull();
    expect(cappedRetention("30", undefined)).toBeNull();
  });

  test("an adapter knows the plan's cap before any refusal", () => {
    const send = async () => new Response(null, { status: 204 });
    expect(createHappyViewAdapter({ send }).knownPlanLimit("log_retention_days")).toBeUndefined();
    const cap = { limit: "log_retention_days", max: 1, action: { url: "https://example.test/settings", label: "Change plan" } };
    expect(createHappyViewAdapter({ send, planLimits: [cap] }).knownPlanLimit("log_retention_days")).toEqual(cap);
  });

  test("past the plan's cap, or forever, is over it", () => {
    const cap = { limit: "log_retention_days", max: 7 };
    expect(overRetention(KEY, "7", cap)).toBe(false);
    expect(overRetention(KEY, "8", cap)).toBe(true);
    expect(overRetention(KEY, "0", cap)).toBe(true);
  });

  test("saves with a PUT of the setting", async () => {
    const calls: { method: string; path: string; json?: unknown }[] = [];
    const api = createHappyViewAdapter({
      send: async ({ method, path, json }: AdminRequest) => {
        calls.push({ method, path, json });
        return new Response(null, { status: 204 });
      },
      ruleEdits: true,
      extrasTimeoutMs: 50,
    });
    await api.setSetting(KEY, "14");
    expect(calls).toEqual([{ method: "PUT", path: `/admin/settings/${KEY}`, json: { value: "14" } }]);
  });

  test("the fixtures refuse more than the plan keeps, naming the cap", async () => {
    const api = createFixtureAdapter();
    expect((await api.listSettings()).find((s) => s.key === KEY)).toMatchObject({ value: "30", source: "env" });
    await expect(api.setSetting(KEY, "30")).rejects.toMatchObject({ planLimit: { limit: "log_retention_days", max: 3 } });
    await api.setSetting(KEY, "1");
    expect((await api.listSettings()).find((s) => s.key === KEY)).toMatchObject({ value: "1", source: "database" });
  });
});
