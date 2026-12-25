import { describe, expect, test } from "bun:test";
import type { ScriptMetric } from "../../data/types";
import { runTimeTop, linePath } from "../../ui/runTime";
import { DEFAULT_METRIC_SORT, nextMetricSort, sortMetrics } from "./metrics";

const metric = (trigger: string, runs: number, p95Ms: number | null, outcomes: Record<string, number> = { ok: runs }): ScriptMetric => ({
  trigger,
  kind: "query",
  layer: "manual",
  runs,
  failures: 0,
  p50Ms: null,
  p95Ms,
  maxMs: null,
  peakMemoryBytes: null,
  outcomes,
  guestMeanMs: null,
  hostMeanMs: null,
});

describe("sorting script performance", () => {
  const rows = [metric("b.get", 5, 40), metric("a.list", 90, null), metric("c.put", 12, 9, { ok: 10, timeout: 2 })];
  const order = (sort = DEFAULT_METRIC_SORT) => sortMetrics(rows, sort).map((m) => m.trigger);

  test("busiest first by default", () => {
    expect(order()).toEqual(["a.list", "c.put", "b.get"]);
  });

  test("a number starts slowest first, with missing ones last; a name starts from A", () => {
    const p95 = nextMetricSort(DEFAULT_METRIC_SORT, "p95");
    expect(p95).toEqual({ key: "p95", desc: true });
    expect(order(p95)).toEqual(["b.get", "c.put", "a.list"]);
    expect(order(nextMetricSort(p95, "p95"))).toEqual(["a.list", "c.put", "b.get"]);
    expect(order(nextMetricSort(DEFAULT_METRIC_SORT, "trigger"))).toEqual(["a.list", "b.get", "c.put"]);
    expect(order(nextMetricSort(DEFAULT_METRIC_SORT, "timeouts"))[0]).toBe("c.put");
  });
});

describe("the run time chart", () => {
  test("its scale stops at three times the highest p95, so one slow run doesn't flatten the rest", () => {
    expect(runTimeTop([{ start: "", p50Ms: 2, p95Ms: 10, maxMs: 900 }])).toBe(50);
    expect(runTimeTop([{ start: "", p50Ms: 2, p95Ms: 10, maxMs: 14 }])).toBe(20);
    expect(runTimeTop([])).toBe(1);
  });

  test("a gap breaks the line, and a value alone is a short stroke", () => {
    const y = (v: number) => v;
    expect(linePath([1, 2, null, 3], y)).toBe("M5,1.0L15,2.0M31,3.0h8");
  });
});
