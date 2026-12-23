import { describe, expect, test } from "bun:test";
import type { AdminApi } from "../data/api";
import { h } from "../dom/h";
import { resolveViewer } from "../screens/team/viewer";
import { withDom } from "../testing/dom";
import { gateTabs } from "../ui/tabNav";
import { hosted } from "./instance";
import { gateByViewer, needsRule, viewerOf } from "./viewer";

withDom();

const member = (permissions: string[], isSuper = false) => ({ did: "did:plc:viewer", isSuper, permissions });
const team = (members: unknown[]) => ({ listTeam: () => Promise.resolve(members) }) as unknown as AdminApi;
const settled = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("needsRule (parity audit, Dec 23)", () => {
  test("hides every gated element until the viewer is known", () => {
    expect(needsRule(resolveViewer({ status: "loading" }))).toBe("[data-needs] { display: none !important; }");
  });

  test("shows what the viewer holds and hides the rest", () => {
    const viewer = resolveViewer({ status: "ready", data: [member(["lexicons:read", "plugins:create"]) as never] }, "did:plc:viewer");
    expect(needsRule(viewer)).toBe('[data-needs]:not([data-needs="lexicons:read"]):not([data-needs="plugins:create"]) { display: none !important; }');
  });

  test("hides nothing for the super user or an owner whose team can't be read", () => {
    expect(needsRule(resolveViewer({ status: "ready", data: [member([], true) as never] }, "did:plc:viewer"))).toBe("");
    expect(needsRule(resolveViewer({ status: "error" }))).toBe("");
  });

  test("a named viewer who can't read the team is offered nothing, as the old dashboard did", () => {
    expect(needsRule(resolveViewer({ status: "error" }, "did:plc:viewer"))).toBe("[data-needs] { display: none !important; }");
  });

  test("ignores a permission that isn't a plain key, so it can't break out of the selector", () => {
    const viewer = resolveViewer({ status: "ready", data: [member(['x"] *{} [y', "jobs:read"]) as never] }, "did:plc:viewer");
    expect(needsRule(viewer)).toBe('[data-needs]:not([data-needs="jobs:read"]) { display: none !important; }');
  });
});

describe("gateByViewer", () => {
  test("follows the hosted instance's viewer into the page's style", async () => {
    const api = team([member(["jobs:read"])]);
    hosted.set({ status: "loading", label: "Loading…" });
    const stop = gateByViewer();
    const sheet = () => [...document.adoptedStyleSheets].at(-1)!;
    const text = () => [...sheet().cssRules].map((r) => r.cssText).join("");
    expect(text()).toBe("");
    hosted.set({ status: "ready", instance: { key: "a", api, basePath: "", viewerDid: "did:plc:viewer" } });
    expect(text()).toContain("display: none");
    expect(text()).not.toContain("jobs:read");
    await settled();
    expect(viewerOf({ api, viewerDid: "did:plc:viewer" }).get().ready).toBe(true);
    expect(text()).toContain('[data-needs="jobs:read"]');
    const count = document.adoptedStyleSheets.length;
    stop();
    expect(document.adoptedStyleSheets.length).toBe(count - 1);
  });
});

describe("gateTabs", () => {
  const nav = (current: string) =>
    h(
      "nav",
      null,
      h(
        "ul",
        null,
        ["/api/clients", "/api/keys", "/api/xrpc-proxy"].map((path) =>
          h("li", null, h("a", { class: "hv-tab", href: path, "data-path": path, "aria-current": path === current ? "page" : undefined }, path)),
        ),
      ),
    );
  const needs = { "/api/clients": "api-clients:view", "/api/xrpc-proxy": "settings:manage" };
  const hidden = (el: Element) => [...el.querySelectorAll("li")].map((li) => li.hidden);

  test("hides the tabs the viewer can't read and stays on an allowed one", () => {
    const tabs = nav("/api/keys");
    expect(gateTabs(tabs, needs, (p) => p === "api-clients:view")).toBeNull();
    expect(hidden(tabs)).toEqual([false, false, true]);
  });

  test("names the first allowed tab when the current one is hidden", () => {
    const tabs = nav("/api/clients");
    expect(gateTabs(tabs, needs, () => false)).toBe("/api/keys");
    expect(hidden(tabs)).toEqual([true, false, true]);
  });
});
