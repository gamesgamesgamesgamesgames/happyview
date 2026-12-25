import { describe, expect, test } from "bun:test";
import { withDom } from "../testing/dom";
import { drawCrumbs, drawNav } from "./draw";
import { coreNav } from "./nav";

withDom();

const nav = () => {
  const element = document.createElement("nav");
  document.body.replaceChildren(element);
  return element;
};

describe("the sidebar", () => {
  test("group headers are buttons with their state, and the current item is marked", () => {
    localStorage.clear();
    const element = nav();
    drawNav(element, coreNav("/v3"), "/v3/lexicons/com.example.post", { docs: "https://docs.example" });
    const toggle = element.querySelector<HTMLButtonElement>("[data-hv-nav-group=data]")!;
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(toggle.getAttribute("aria-controls")).toBe("hv-nav-data");
    expect(toggle.textContent).toBe("Data");
    expect(element.querySelector('a[href="/v3/lexicons"]')!.getAttribute("aria-current")).toBe("page");
    expect(element.querySelector('a[href="/v3/scripts"]')!.hasAttribute("aria-current")).toBe(false);
    expect(element.querySelector("[aria-disabled=true]")!.textContent).toBe("OverviewSoon");
    const docs = element.querySelector<HTMLAnchorElement>('.hv-nav-list--top a[href="https://docs.example"]')!;
    expect(docs.target).toBe("_blank");
    expect(docs.textContent).toBe("Docs(opens in a new tab)");
  });

  test("an item carries its permission and its badge, read out after its name (parity audit, Dec 23)", () => {
    localStorage.clear();
    const element = nav();
    const badges = { scripts: { text: "3", label: "3 unresolved dead letters", tone: "danger" as const } };
    drawNav(element, coreNav("/v3", { badges }), "/v3/jobs");
    const scripts = element.querySelector<HTMLAnchorElement>('a[href="/v3/scripts"]')!;
    expect(scripts.closest("li")!.dataset.needs).toBe("scripts:read script-variables:read dead-letters:read metrics:read");
    expect(element.querySelector('a[href="/v3/plugins"]')!.closest("li")!.dataset.needs).toBe("plugins:read");
    expect(scripts.querySelector(".hv-badge--danger")!.textContent).toBe("3");
    expect(scripts.textContent).toBe("Scripts3, 3 unresolved dead letters");
    expect(element.querySelector('a[href="/v3/lexicons"]')!.closest("li")!.hasAttribute("data-needs")).toBe(false);
    drawNav(element, coreNav("/v3", {}), "/v3/jobs");
    expect(element.querySelector('a[href="/v3/scripts"] .hv-badge')).toBeNull();
  });

  test("a group collapsed before stays collapsed", () => {
    localStorage.setItem("hv-nav-collapsed", JSON.stringify(["metrics"]));
    const element = nav();
    drawNav(element, coreNav("/v3"), "/v3/jobs");
    expect(element.querySelector("[data-hv-nav-group=metrics]")!.getAttribute("aria-expanded")).toBe("false");
    expect(element.querySelector<HTMLElement>("#hv-nav-metrics")!.hidden).toBe(true);
    expect(element.querySelector<HTMLElement>("#hv-nav-data")!.hidden).toBe(false);
    localStorage.clear();
  });

  test("another page of the same sidebar moves the mark and keeps the links", () => {
    const element = nav();
    drawNav(element, coreNav("/v3"), "/v3/jobs");
    const jobs = element.querySelector<HTMLAnchorElement>('a[href="/v3/jobs"]')!;
    jobs.focus();
    drawNav(element, coreNav("/v3"), "/v3/scripts");
    expect(element.querySelector('a[href="/v3/jobs"]')).toBe(jobs);
    expect(jobs.hasAttribute("aria-current")).toBe(false);
    expect(element.querySelector('a[href="/v3/scripts"]')!.getAttribute("aria-current")).toBe("page");
    expect(document.activeElement).toBe(jobs);
  });

  test("a different sidebar is drawn afresh, and the focused link keeps focus", () => {
    const element = nav();
    drawNav(element, coreNav("/v3"), "/v3/jobs");
    element.querySelector<HTMLAnchorElement>('a[href="/v3/jobs"]')!.focus();
    drawNav(element, coreNav("/v3", { hide: ["spaces"] }), "/v3/jobs");
    expect(element.querySelector('a[href="/v3/spaces"]')).toBeNull();
    expect(document.activeElement?.getAttribute("href")).toBe("/v3/jobs");
  });
});

describe("the breadcrumb", () => {
  test("links up the trail, the page last and current, identifiers in mono", () => {
    const element = nav();
    drawCrumbs(element, [{ label: "Lexicons", to: "/v3/lexicons" }, { label: "com.example.post", mono: true, to: "/v3/lexicons/com.example.post" }]);
    const items = [...element.querySelectorAll("li")];
    expect(items.map((li) => li.innerHTML)).toEqual(['<a href="/v3/lexicons" data-keep="crumb /v3/lexicons">Lexicons</a>', '<span aria-current="page"><span class="hv-mono">com.example.post</span></span>']);
  });
});
