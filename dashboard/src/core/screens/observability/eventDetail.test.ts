import { describe, expect, test } from "bun:test";
import { createHappyViewAdapter, type AdminRequest } from "../../data/happyview";
import type { LogEvent } from "../../data/types";
import { withDom } from "../../testing/dom";
import { CATEGORIES } from "../logs/eventQuery";
import { eventDetail, grantOf, otherDetail } from "./eventDetail";

withDom();

const event = (type: string, detail: unknown): LogEvent => ({ id: "e1", type, severity: "info", actorDid: null, subject: null, detail, createdAt: "2026-12-23T10:00:00Z" });

describe("an event's detail", () => {
  test("known keys are laid out, the rest kept as other detail", () => {
    const failed = event("script.error", { error: "boom", errorType: "runtime", line: 2, method: "a.b.c", duration_ms: 12, script_source: "x\ny\n", extra: 1 });
    expect(otherDetail(failed)).toEqual({ extra: 1 });
    const shown = eventDetail(failed, { name: (did) => did });
    expect(shown.textContent).toContain("line 2");
    expect(shown.textContent).toContain("12.0 ms");
    expect(shown.querySelectorAll(".hv-code, pre").length).toBeGreaterThan(0);
    expect(otherDetail(event("lexicon.published", {}))).toBeNull();
  });

  test("a grant's reads are listed only under the event that made it", () => {
    const granted = event("space.access_granted", { grant_id: "g1", reason: "spam report", scope: "space" });
    expect(grantOf(granted)).toBe("g1");
    expect(grantOf(event("space.access_revoked", { grant_id: "g1" }))).toBeUndefined();
    expect(otherDetail(granted)).toEqual({ scope: "space" });
    expect(eventDetail(granted, { name: (did) => did }).textContent).toContain("spam report");
  });

  test("the categories cover what the old dashboard offered", () => {
    for (const c of ["lexicon", "record", "script", "admin", "backfill", "plugin", "linked_repo"]) expect(CATEGORIES as readonly string[]).toContain(c);
  });

  test("the adapter reads a grant's reads a page at a time", async () => {
    const calls: string[] = [];
    const send = async ({ path, query }: AdminRequest) => {
      calls.push(query && query.toString() ? `${path}?${query}` : path);
      return new Response(JSON.stringify({ events: [{ id: "r1", event_type: "space.get", severity: "info", actor_did: "did:me", subject: "g1", detail: { action: "records" }, created_at: "2026-12-23 10:00:00" }], cursor: "c2" }), { status: 200 });
    };
    const api = createHappyViewAdapter({ send });
    expect(await api.listGrantReads("g1")).toEqual({
      events: [{ id: "r1", type: "space.get", severity: "info", actorDid: "did:me", subject: "g1", detail: { action: "records" }, createdAt: "2026-12-23T10:00:00Z" }],
      cursor: "c2",
    });
    await api.listGrantReads("g1", "c2");
    expect(calls).toEqual(["/admin/spaces/access-grants/g1/reads", "/admin/spaces/access-grants/g1/reads?cursor=c2"]);
  });
});
