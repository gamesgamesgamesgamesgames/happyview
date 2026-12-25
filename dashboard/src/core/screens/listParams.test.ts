import { describe, expect, test } from "bun:test";
import { createFixtureAdapter } from "../data/fixtures";
import { clientQuery } from "./apiClients/clientRules";
import { keyQuery } from "./api/rules";
import { repoQuery } from "./linkedRepos/grants";
import { recordQuery } from "./lexicons/rules";

const state = (sort: string, descending: boolean, filters: Record<string, { choice?: string }> = {}) => ({ sort, descending, filters });

describe("HAP-623 list params", () => {
  test("each list asks with the instance's own names", () => {
    expect(clientQuery(" app ", state("type", true, { type: { choice: "public" }, status: { choice: "disabled" } }))).toEqual({
      q: "app",
      filters: { client_type: "public", active: "false" },
      sort: "client_type",
      dir: "desc",
    });
    expect(keyQuery("", state("used", false, { status: { choice: "revoked" }, permission: { choice: "lexicons:read" } }))).toEqual({
      q: undefined,
      filters: { revoked: "true", permission: "lexicons:read" },
      sort: "last_used_at",
      dir: "asc",
    });
    expect(repoQuery("alice", state("refreshed", true, { status: { choice: "needs_reauth" } }))).toEqual({
      q: "alice",
      filters: { status: "needs_reauth" },
      sort: "last_refreshed_at",
      dir: "desc",
    });
  });

  test("record filters: days are whole and local, a field needs its value, and To before From is refused", () => {
    const q = recordQuery({ account: "did:plc:abc", from: "2026-12-01", to: "2026-12-01", field: "title", value: "1000" }, "asc");
    expect(q).toEqual({
      dir: "asc",
      did: "did:plc:abc",
      after: new Date("2026-12-01T00:00:00").toISOString(),
      before: new Date("2026-12-02T00:00:00").toISOString(),
      field: "title",
      value: "1000",
    });
    expect(recordQuery({ account: "", from: "", to: "", field: "title", value: "" })).toBe("Give the value the key should equal.");
    expect(recordQuery({ account: "", from: "2026-12-03", to: "2026-12-01", field: "", value: "" })).toBe("From has to be on or before To.");
    // A handle is resolved by the caller, not sent as a DID.
    expect(recordQuery({ account: "alice.test", from: "", to: "", field: "", value: "" })).toEqual({});
  });

  test("the fixtures page and filter like the instance", async () => {
    const api = createFixtureAdapter({ latencyMs: 0 });
    const all = await api.pageApiClients({});
    expect(all.cursor).toBeNull();
    const first = await api.pageApiClients({ sort: "name", dir: "asc", limit: 1 });
    expect(first.items).toHaveLength(Math.min(1, all.items.length));
    const active = await api.pageApiClients({ filters: { active: "true" } });
    expect(active.items.every((c) => c.active)).toBe(true);
    await expect(api.pageApiKeys({ sort: "nope" })).rejects.toThrow("Unknown sort");
    const merged = await api.listJobs({ includeBackfills: true, type: "happyview.backfill" });
    expect(merged.jobs.every((j) => j.type === "happyview.backfill")).toBe(true);
    expect(merged.backfillsMerged).toBe(true);
  });
});
