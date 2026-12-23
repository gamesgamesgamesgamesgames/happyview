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
const team = (members: unknown[]) => ({ getCaller: () => Promise.resolve(null), listTeam: () => Promise.resolve(members) }) as unknown as AdminApi;
const settled = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("needsRule (parity audit, Dec 23)", () => {
  test("hides every gated element until the viewer is known", () => {
    expect(needsRule(resolveViewer({ status: "loading" }))).toBe("[data-needs] { display: none !important; }");
  });

  test("shows what the viewer holds and hides the rest", () => {
    const viewer = resolveViewer({ status: "ready", data: [member(["lexicons:read", "plugins:create"]) as never] }, "did:plc:viewer");
    expect(needsRule(viewer)).toBe('[data-needs]:not([data-needs~="lexicons:read"]):not([data-needs~="plugins:create"]) { display: none !important; }');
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
    expect(needsRule(viewer)).toBe('[data-needs]:not([data-needs~="jobs:read"]) { display: none !important; }');
  });
});

describe("an element any one of several permissions opens (Dead Letters, Dec 23)", () => {
  test("shows for a viewer holding just one of them, and hides for one holding none", () => {
    const page = h(
      "ul",
      null,
      h("li", { "data-needs": "scripts:read script-variables:read dead-letters:read metrics:read" }, "Scripts"),
      h("li", { "data-needs": "plugins:read" }, "Plugins"),
    );
    const hiddenBy = (permissions: string[]) => {
      const rule = needsRule(resolveViewer({ status: "ready", data: [member(permissions) as never] }, "did:plc:viewer"));
      const selector = rule.slice(0, rule.indexOf(" {"));
      return [...page.querySelectorAll(selector)].map((li) => li.textContent);
    };
    expect(hiddenBy(["dead-letters:read"])).toEqual(["Plugins"]);
    expect(hiddenBy(["lexicons:read"])).toEqual(["Scripts", "Plugins"]);
    expect(hiddenBy(["plugins:read", "metrics:read"])).toEqual([]);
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
    expect(text()).toContain('[data-needs~="jobs:read"]');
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

describe("viewerOf: the caller's own permissions (GET /admin/me)", () => {
  const noTeam = () => Promise.reject(new Error("users:read"));

  test("a member without users:read still gets theirs, and the team isn't read", async () => {
    let teamRead = false;
    const api = {
      getCaller: () => Promise.resolve({ did: "did:plc:member", isSuper: false, permissions: ["dead-letters:read"] }),
      listTeam: () => ((teamRead = true), noTeam()),
    } as unknown as AdminApi;
    const store = viewerOf({ api, viewerDid: "did:plc:member" });
    await settled();
    const viewer = store.get();
    expect(viewer).toMatchObject({ ready: true, all: false, did: "did:plc:member", permissions: ["dead-letters:read"] });
    expect(viewer.holds("dead-letters:read")).toBe(true);
    expect(viewer.holds("scripts:read")).toBe(false);
    expect(teamRead).toBe(false);
  });

  test("a super caller holds everything", async () => {
    const api = { getCaller: () => Promise.resolve({ did: "did:plc:owner", isSuper: true, permissions: [] }), listTeam: noTeam } as unknown as AdminApi;
    const store = viewerOf({ api });
    await settled();
    expect(store.get()).toMatchObject({ ready: true, all: true });
    expect(store.get().holds("users:delete")).toBe(true);
  });

  test("a release without the route, or a failed read, falls back to the team", async () => {
    const older = { getCaller: () => Promise.resolve(null), listTeam: () => Promise.resolve([member(["stats:read"])]) } as unknown as AdminApi;
    const failing = { getCaller: () => Promise.reject(new Error("down")), listTeam: () => Promise.resolve([member(["events:read"])]) } as unknown as AdminApi;
    const a = viewerOf({ api: older, viewerDid: "did:plc:viewer" });
    const b = viewerOf({ api: failing, viewerDid: "did:plc:viewer" });
    await settled();
    expect(a.get().holds("stats:read")).toBe(true);
    expect(b.get().holds("events:read")).toBe(true);
  });
});
