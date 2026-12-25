import { describe, expect, test } from "bun:test";
import { withDom } from "../../../core/testing/dom";
import { overviewBody } from "./view";

withDom();

describe("the base Overview (parity audit, Dec 23)", () => {
  test("shows the totals and every collection by its count, most first", () => {
    const [stats, section] = overviewBody({
      records: 12_345,
      collections: 3,
      byCollection: [
        { collection: "com.example.like", count: 10 },
        { collection: "com.example.post", count: 12_000 },
        { collection: "com.example.follow", count: 10 },
      ],
    });
    expect([...stats!.querySelectorAll("dt")].map((dt) => dt.textContent)).toEqual(["Records", "Collections"]);
    expect(stats!.querySelectorAll("dd")[1]!.textContent).toBe("3");
    const rows = [...section!.querySelectorAll("tbody tr")].map((tr) => [...tr.children].map((c) => c.textContent));
    expect(rows).toEqual([
      ["com.example.post", "12,000"],
      ["com.example.follow", "10"],
      ["com.example.like", "10"],
    ]);
  });

  test("an instance with no records says so", () => {
    const [, section] = overviewBody({ records: 0, collections: 0, byCollection: [] });
    expect(section!.querySelector("table")).toBeNull();
    expect(section!.textContent).toContain("No records yet.");
  });
});
