import { describe, expect, test } from "bun:test";
import { withDom } from "../testing/dom";
import { stackedBars, steps, topList, totalsBy } from "./bars";

withDom();

const keys = [
  { key: "query", label: "Queries", colour: 1 as const },
  { key: "other", label: "Other", colour: 6 as const },
];

describe("stackedBars", () => {
  test("every step has a slot, empty or not", () => {
    expect(steps("2026-12-01T00:30:00Z", "2026-12-01T03:00:00Z", "1h")).toEqual(["2026-12-01T00:00:00.000Z", "2026-12-01T01:00:00.000Z", "2026-12-01T02:00:00.000Z"]);
  });

  test("the legend names only kinds with something in the range, and the summary says the busiest step", () => {
    const points = [
      { start: "2026-12-01T00:00:00Z", total: 3, by: { query: 3 } },
      { start: "2026-12-01T02:00:00Z", total: 5, by: { query: 5 } },
    ];
    expect(totalsBy(points, keys)).toEqual({ query: 8, other: 0 });
    const chart = stackedBars({ title: "XRPC requests", points, keys, from: "2026-12-01T00:00:00Z", to: "2026-12-01T03:00:00Z", step: "1h" });
    expect([...chart.querySelectorAll(".hv-bars-legend li")].map((li) => li.textContent)).toEqual(["Queries 8"]);
    expect(chart.querySelector("svg")!.getAttribute("aria-label")).toBe("XRPC requests: Queries 8; busiest hour 02:00 with 5");
    expect(chart.querySelectorAll("rect")).toHaveLength(2);
    expect(chart.querySelector("rect")!.style.getPropertyValue("fill")).toBe("var(--hv-chart-1)");
  });

  test("an unfinished last day is marked", () => {
    const points = [{ start: "2026-12-02T00:00:00Z", total: 1, by: { query: 1 } }];
    const chart = stackedBars({ title: "t", points, keys, from: "2026-12-01T00:00:00Z", to: "2026-12-03T00:00:00Z", step: "1d", partialLast: true });
    expect(chart.querySelector("g.hv-bars-partial title")!.textContent).toContain("so far");
  });
});

describe("topList", () => {
  test("bars run against the first, and an empty list says so", () => {
    const list = topList({ title: "Most", empty: "None.", rows: [{ label: "a", value: 10, note: "1 failed" }, { label: "b", value: 5 }] });
    expect([...list.querySelectorAll<HTMLElement>(".hv-top-bar > span")].map((s) => s.style.getPropertyValue("width"))).toEqual(["100%", "50%"]);
    expect(list.querySelector(".hv-top-note")!.textContent).toBe("1 failed");
    expect(topList({ title: "Most", empty: "None.", rows: [] }).querySelector(".hv-sub")!.textContent).toBe("None.");
  });
});
