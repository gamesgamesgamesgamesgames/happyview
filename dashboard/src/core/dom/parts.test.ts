import { describe, expect, test } from "bun:test";
import type { AdminApi } from "../data/api";
import { withDom } from "../testing/dom";
import { liveChart } from "../ui/liveChart";
import { memberNames } from "../ui/memberName";
import { tabNav } from "../ui/tabNav";
import { stackedTable } from "./bits";
import { codeView } from "./code";
import { h } from "./h";
import { pager } from "./pager";

withDom();

const wait = () => new Promise((done) => setTimeout(done, 0));

describe("pager", () => {
  test("nothing for one page; otherwise where you are, with Previous off on the first", () => {
    const none = { label: "Pages", pageSize: 50, total: undefined, onPrevious: () => {}, onNext: () => {} };
    expect(pager({ ...none, index: 0, shown: 3, hasNext: false })).toBeNull();
    const nav = pager({ ...none, index: 1, shown: 20, hasNext: false })!;
    expect(nav.querySelector(".hv-pager-status")!.textContent).toBe("51–70");
    const [previous, next] = nav.querySelectorAll("button");
    expect([previous!.disabled, next!.disabled]).toEqual([false, true]);
  });
});

describe("codeView", () => {
  test("numbers each line and names the block", () => {
    const view = codeView('{\n  "a": 1\n}\n', "Detail");
    expect(view.querySelector(".hv-code-head")!.textContent).toBe("Detail");
    expect([...view.querySelectorAll(".hv-code-gutter")].map((g) => g.textContent)).toEqual(["1", "2", "3"]);
  });
});

describe("tabNav", () => {
  test("puts the instance's base on each tab and marks the current one", () => {
    const nav = h("nav", null, h("a", { class: "hv-tab", href: "/observability" }, "Pipeline"), h("a", { class: "hv-tab", href: "/observability/events" }, "Events"));
    tabNav(nav, "/projects/p", "/observability/events");
    tabNav(nav, "/projects/p", "/observability/events");
    const [first, second] = nav.querySelectorAll("a");
    expect(first!.getAttribute("href")).toBe("/projects/p/observability");
    expect(second!.getAttribute("aria-current")).toBe("page");
    expect(first!.hasAttribute("aria-current")).toBe(false);
  });
});

describe("memberNames", () => {
  test("a team member's handle, else the DID", async () => {
    const api = {
      listTeam: async () => [{ did: "did:plc:a", handle: "alice.test" }],
      resolveIdentity: async () => ({ did: "did:plc:b", handle: null }),
    } as unknown as AdminApi;
    const name = memberNames(api, new AbortController().signal);
    const alice = name("did:plc:a");
    const bob = name("did:plc:b");
    await wait();
    await wait();
    expect([alice.textContent, alice.title]).toEqual(["@alice.test", "did:plc:a"]);
    expect([bob.textContent, bob.className]).toEqual(["did:plc:b", "hv-mono hv-break"]);
  });

  test("a handle once found is shown at once", async () => {
    const api = { listTeam: async () => [{ did: "did:plc:a", handle: "alice.test" }] } as unknown as AdminApi;
    const name = memberNames(api, new AbortController().signal);
    const first = name("did:plc:a");
    await wait();
    await wait();
    expect(name("did:plc:a").outerHTML).toBe(first.outerHTML);
  });
});

describe("liveChart", () => {
  test("says what it has read, and breaks its line at a gap", () => {
    const chart = liveChart({
      title: "Lag",
      samples: [
        { at: 1000, value: 5 },
        { at: 6000, value: 7 },
        { at: 6001, value: null },
        { at: 30000, value: 9 },
      ],
      format: (n) => `${n} ms`,
      now: 30000,
    });
    expect(chart.querySelector("svg")!.getAttribute("aria-label")).toBe("Lag since this page opened: now 9 ms, highest 9 ms, lowest 5 ms");
    expect(chart.querySelectorAll("path")).toHaveLength(3);
    expect(chart.querySelector(".hv-live-chart-now")!.textContent).toBe("9 ms");
  });
});

describe("stacked tables", () => {
  test("each cell is labelled with its column, across spans, and actions stay unlabelled", () => {
    const table = stackedTable(
      h(
        "table",
        { class: "hv-table" },
        h("thead", null, h("tr", null, h("th", { colspan: "2" }, "Name"), h("th", null, "Status"), h("th", null, h("span", { class: "hv-visually-hidden" }, "Actions")))),
        h("tbody", null, h("tr", null, h("td", null, "a"), h("td", null, "b"), h("td", null, "ok"), h("td", { class: "hv-actions-cell" }, "…"))),
      ),
    );
    expect(table.classList.contains("hv-table--stack-container")).toBe(true);
    expect([...table.querySelectorAll("td")].map((td) => td.dataset.label ?? null)).toEqual(["Name", "Name", "Status", null]);
  });
});

describe("redrawChanged", () => {
  test("leaves what reads the same, and swaps only the children that changed", async () => {
    const { redrawChanged } = await import("./h");
    const slot = h("div", null, h("dl", { class: "hv-facts" }, h("div", null, "status: running"), h("div", null, "ran for 1s")));
    const list = slot.firstElementChild!;
    const [status] = list.children;
    redrawChanged(slot, h("dl", { class: "hv-facts" }, h("div", null, "status: running"), h("div", null, "ran for 1s")));
    expect(slot.firstElementChild).toBe(list);
    redrawChanged(slot, h("dl", { class: "hv-facts" }, h("div", null, "status: running"), h("div", null, "ran for 4s")));
    expect(slot.firstElementChild).toBe(list);
    expect(list.children[0]).toBe(status!);
    expect(list.children[1]!.textContent).toBe("ran for 4s");
    redrawChanged(slot, h("p", null, "gone"));
    expect(slot.innerHTML).toBe("<p>gone</p>");
  });
});
