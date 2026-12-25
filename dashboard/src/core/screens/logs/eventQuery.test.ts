import { describe, expect, test } from "bun:test";
import { activeEventFilters, eventQuery, NO_EVENT_FILTERS, rangeProblem, readEventFilters, writeEventFilters } from "./eventQuery";

describe("Observability › Events filters (Trezy, Dec 2: search/sort/filter, server-side)", () => {
  test("the URL round-trips, keeps the page's other parameters, and drops unknown values", () => {
    const f = readEventFilters(new URLSearchParams("q=did:plc&severity=error,bogus,warn&category=script&when=7d&fixture=normal"));
    expect(f).toEqual({ q: "did:plc", severity: ["error", "warn"], category: ["script"], when: "7d", from: "", to: "" });
    const out = writeEventFilters(f, new URLSearchParams("fixture=normal&severity=info"));
    expect(out.get("fixture")).toBe("normal");
    expect(out.get("severity")).toBe("warn,error");
    expect(readEventFilters(out)).toEqual({ ...f, severity: ["warn", "error"] });
    expect(writeEventFilters(NO_EVENT_FILTERS).toString()).toBe("");
    expect(readEventFilters(new URLSearchParams("when=forever")).when).toBe("");
  });
  test("the instance gets comma lists, a subject substring, and a window measured back from now", () => {
    const now = Date.parse("2026-12-03T12:00:00Z");
    expect(eventQuery({ ...NO_EVENT_FILTERS, q: "  app.bsky ", severity: ["warn", "error"], category: ["record", "script"], when: "24h" }, now)).toEqual({
      subject: "app.bsky",
      severity: "warn,error",
      category: "record,script",
      after: "2026-12-02T12:00:00.000Z",
    });
    expect(eventQuery(NO_EVENT_FILTERS, now)).toEqual({});
  });
  test("custom dates are whole local days, the end inclusive; a backwards range is refused", () => {
    const q = eventQuery({ ...NO_EVENT_FILTERS, when: "custom", from: "2026-12-01", to: "2026-12-02" }, 0);
    expect(Date.parse(q.before!) - Date.parse(q.after!)).toBe(2 * 86_400_000);
    expect(rangeProblem({ ...NO_EVENT_FILTERS, when: "custom", from: "2026-12-03", to: "2026-12-01" })).toMatch(/after/);
    expect(writeEventFilters({ ...NO_EVENT_FILTERS, when: "24h", from: "2026-12-01" }).has("from")).toBe(false);
  });
  test("each kind of filter counts once", () => {
    expect(activeEventFilters({ q: "x", severity: ["info", "warn"], category: [], when: "custom", from: "", to: "" })).toBe(2);
  });
});

describe("Events filters, hardened (review, Dec 3)", () => {
  test("a hand-edited date in the URL is dropped, not thrown", async () => {
    const { validDay } = await import("./eventQuery");
    const f = readEventFilters(new URLSearchParams("when=custom&from=abc&to=2026-02-30"));
    expect([f.from, f.to]).toEqual(["", ""]);
    expect(() => eventQuery(f, 0)).not.toThrow();
    expect(validDay("2026-12-01")).toBe("2026-12-01");
  });
  test("the end of a custom range is the next calendar day's local midnight, daylight saving or not", () => {
    // Pinned to a zone with daylight saving, so the test exercises it wherever it runs.
    const was = process.env.TZ;
    process.env.TZ = "America/Chicago";
    try {
      const fallBack = eventQuery({ ...NO_EVENT_FILTERS, when: "custom", from: "2026-11-01", to: "2026-11-01" }, 0);
      expect(Date.parse(fallBack.before!) - Date.parse(fallBack.after!)).toBe(25 * 3_600_000);
      const springForward = eventQuery({ ...NO_EVENT_FILTERS, when: "custom", from: "2026-03-08", to: "2026-03-08" }, 0);
      expect(Date.parse(springForward.before!) - Date.parse(springForward.after!)).toBe(23 * 3_600_000);
    } finally {
      if (was === undefined) delete process.env.TZ;
      else process.env.TZ = was;
    }
  });
});
