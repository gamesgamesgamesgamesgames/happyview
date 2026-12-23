import { describe, expect, test } from "bun:test";
import { byCollection, byDay, coverage, rangeWindows, seriesTotal, topBy, versus } from "./analyticsFigures";

describe("Analytics figures (scope approved Dec 3)", () => {
  test("the range and the one before it are the same length, ending at the hour", () => {
    const w = rangeWindows(24, Date.parse("2026-12-03T15:42:00Z"));
    expect(w.current).toEqual({ from: "2026-12-02T15:00:00.000Z", to: "2026-12-03T15:00:00.000Z" });
    expect(w.previous).toEqual({ from: "2026-12-01T15:00:00.000Z", to: "2026-12-02T15:00:00.000Z" });
  });
  test("retention decides what shows and whether the range before can be compared", () => {
    expect(coverage(3, 24)).toEqual({ shows: "all", compares: true });
    expect(coverage(undefined, 24 * 30)).toEqual({ shows: "all", compares: true });
    expect(coverage(40, 24 * 30)).toEqual({ shows: "all", compares: false });
  });
  test("hours sum into UTC days; totals sum the points", () => {
    const p = (start: string, live: number) => ({ start, total: live, by: { live } });
    const days = byDay([p("2026-12-01T22:00:00Z", 1), p("2026-12-01T23:00:00Z", 2), p("2026-12-02T00:00:00Z", 5)]);
    expect(days.map((d) => [d.start.slice(0, 10), d.by.live])).toEqual([["2026-12-01", 3], ["2026-12-02", 5]]);
    expect(seriesTotal({ step: "1h", from: "", to: "", points: days })).toBe(8);
    expect(seriesTotal(null)).toBeUndefined();
  });
  test("ingest rows fold into collections, the slowest action's p95 kept", () => {
    const row = (action: string, records: number, p95Ms: number | null, failed = 0) => ({ collection: "a.b.c", action, records, perSecond: 0, p50Ms: null, p95Ms, scriptShare: null, failed, timeouts: 1 });
    expect(byCollection([row("create", 10, 4, 2), row("delete", 5, 9)])).toEqual([{ collection: "a.b.c", records: 15, failed: 2, timeouts: 2, deadLettered: 0, p95Ms: 9 }]);
  });
  test("top lists leave out zeros and break ties by name", () => {
    const rows = [{ n: "b", v: 3 }, { n: "a", v: 3 }, { n: "c", v: 0 }];
    expect(topBy(rows, (r) => r.v, (r) => r.n).map((r) => r.n)).toEqual(["a", "b"]);
  });
  test("a change is said plainly, and not without a baseline", () => {
    expect(versus(120, 100, "7 days")).toBe("up 20% on the previous 7 days");
    expect(versus(1, undefined, "7 days")).toBeUndefined();
  });
});

describe("Analytics, reviewed (Dec 3)", () => {
  test("counters are kept at least 35 days; 0 keeps everything", async () => {
    const { coverage, counterDays } = await import("./analyticsFigures");
    expect(counterDays(3)).toBe(35);
    expect(counterDays(0)).toBe(Infinity);
    expect(coverage(3, 24 * 7)).toEqual({ shows: "all", compares: true });
    expect(coverage(3, 24 * 30)).toEqual({ shows: "all", compares: false });
    expect(coverage(0, 24 * 30)).toEqual({ shows: "all", compares: true });
  });
  test("a window counted only partway through is no baseline", async () => {
    const { countedFromStart } = await import("./analyticsFigures");
    const s = (start: string) => ({ step: "1h" as const, from: "", to: "", points: [{ start, total: 1, by: {} }] });
    expect(countedFromStart(s("2026-12-01T00:00:00Z"), "2026-12-01T00:00:00Z")).toBe(true);
    expect(countedFromStart(s("2026-12-01T09:00:00Z"), "2026-12-01T00:00:00Z")).toBe(false);
    expect(countedFromStart({ step: "1h", from: "", to: "", points: [] }, "2026-12-01T00:00:00Z")).toBe(false);
    expect(countedFromStart(null, "2026-12-01T00:00:00Z")).toBe(false);
  });
  test("day charts start at the first whole UTC day", async () => {
    const { dayChartWindow } = await import("./analyticsFigures");
    expect(dayChartWindow("2026-11-26T15:00:00.000Z", "2026-12-03T15:00:00.000Z").from).toBe("2026-11-27T00:00:00.000Z");
  });
  test("failing collections rank by failed only, timeouts breaking ties", async () => {
    const { failing } = await import("./analyticsFigures");
    const c = (collection: string, failed: number, timeouts: number) => ({ collection, records: 10, failed, timeouts, deadLettered: timeouts, p95Ms: null });
    expect(failing([c("a", 1, 9), c("b", 2, 0), c("c", 1, 0), c("d", 0, 5)]).map((r) => r.collection)).toEqual(["b", "a", "c"]);
  });
});

test("ingest figures say when a short plan's retention covers less than the range (re-check, Dec 3)", async () => {
  const { ingestDays } = await import("./analyticsFigures");
  expect(ingestDays(7, 24 * 30)).toBe(7);
  expect(ingestDays(7, 24 * 7)).toBeUndefined();
  expect(ingestDays(0, 24 * 30)).toBeUndefined();
  expect(ingestDays(undefined, 24 * 30)).toBeUndefined();
});
