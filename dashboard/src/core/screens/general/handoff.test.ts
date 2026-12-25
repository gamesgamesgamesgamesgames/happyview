import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { createFixtureAdapter } from "../../data/fixtures";
import { createHappyViewAdapter, type AdminRequest } from "../../data/happyview";
import { arrangeSettings } from "./settings";
import { handoffSettingOn } from "./handoff";

function memoryStorage(): Storage {
  const items = new Map<string, string>();
  return {
    get length() {
      return items.size;
    },
    clear: () => items.clear(),
    getItem: (k) => items.get(k) ?? null,
    key: (i) => [...items.keys()][i] ?? null,
    removeItem: (k) => void items.delete(k),
    setItem: (k, v) => void items.set(k, v),
  };
}

describe("space hand-off settings", () => {
  beforeEach(() => {
    (globalThis as { sessionStorage?: Storage }).sessionStorage = memoryStorage();
  });
  afterEach(() => {
    delete (globalThis as { sessionStorage?: Storage }).sessionStorage;
  });

  test("are on only at the value that turns each on", () => {
    expect(handoffSettingOn("space_handoff.migrate", "admin")).toBe(true);
    expect(handoffSettingOn("space_handoff.migrate", " admin ")).toBe(true);
    expect(handoffSettingOn("space_handoff.migrate", "on")).toBe(false);
    expect(handoffSettingOn("space_handoff.legacy_migrate", "on")).toBe(true);
    expect(handoffSettingOn("space_handoff.legacy_migrate", "admin")).toBe(false);
    expect(handoffSettingOn("space_handoff.key_export", undefined)).toBe(false);
  });

  test("aren't listed with the other settings", () => {
    const rows = arrangeSettings([
      { key: "space_handoff.migrate", value: "admin", source: "database" },
      { key: "something_else", value: "1", source: "database" },
    ]).flatMap((g) => g.rows.map((r) => r.key));
    expect(rows).toContain("something_else");
    expect(rows).not.toContain("space_handoff.migrate");
  });

  test("change after a sign-in, to off or their own on value", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    await expect(api.spaceIdentity.setHandoffSetting("space_handoff.key_export", "admin")).rejects.toMatchObject({ code: "ReauthRequired" });
    await expect(api.spaceIdentity.setHandoffSetting("space_handoff.key_export", "on")).rejects.toMatchObject({ status: 400 });
    await api.spaceIdentity.reauthSignIn("setting:space_handoff.key_export", "/back");
    await api.spaceIdentity.setHandoffSetting("space_handoff.key_export", "admin");
    expect((await api.listSettings()).find((s) => s.key === "space_handoff.key_export")?.value).toBe("admin");
  });

  test("go to their own route", async () => {
    const calls: { method: string; path: string; json?: unknown }[] = [];
    const send = async ({ method, path, json }: AdminRequest) => {
      calls.push({ method, path, json });
      return new Response(null, { status: 204 });
    };
    const api = createHappyViewAdapter({ send, reauthSignIn: async () => "/login" });
    await api.spaceIdentity.setHandoffSetting("space_handoff.legacy_migrate", "on");
    expect(calls).toEqual([{ method: "PUT", path: "/admin/spaces/identity-settings/space_handoff.legacy_migrate", json: { value: "on" } }]);
  });
});
