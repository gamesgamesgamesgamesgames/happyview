import { describe, expect, test } from "bun:test";
import type { AdminApi } from "../data/api";
import { h } from "../dom/h";
import { setHost } from "../dom/host";
import { withDom } from "../testing/dom";
import { hosted } from "../shell/instance";
import { viewerOf } from "../shell/viewer";

withDom();

const api = { getCaller: () => Promise.resolve(null), listTeam: () => Promise.resolve([{ did: "did:plc:owner", isSuper: true, permissions: [] }]) } as unknown as AdminApi;
const settled = () => new Promise((resolve) => setTimeout(resolve, 0));

async function open(screens: HTMLElement[]): Promise<string[]> {
  // After withDom: the screen registers with the document as it loads.
  await import("./elsewhere");
  const went: string[] = [];
  setHost({ navigate: (to) => void went.push(to), returnTo: () => undefined });
  viewerOf({ api });
  await settled();
  const state = () => h("div", { class: "hv-state" }, h("h2", { class: "hv-state-title" }), h("div", { class: "hv-state-body" }, h("p")));
  document.body.replaceChildren(
    h(
      "div",
      { "data-instance-frame": true },
      h("div", { "data-frame-view": "loading" }, h("p")),
      h("div", { "data-frame-view": "failed" }, state(), h("div", null, h("button", { "data-action": "frame-retry" }))),
      h("div", { "data-frame-view": "empty" }, state()),
      h("div", { "data-frame-view": "ready" }, screens),
    ),
  );
  window.history.replaceState(null, "", "/");
  hosted.set({ status: "loading", label: "Loading…" });
  document.dispatchEvent(new Event("astro:page-load"));
  hosted.set({ status: "ready", instance: { key: String(Math.random()), api, basePath: "" } });
  document.dispatchEvent(new Event("astro:before-swap"));
  return went;
}

describe("the instance's root (parity audit, Dec 23)", () => {
  test("stays put where the host has an Overview", async () => {
    expect(await open([h("div", { "data-screen": "overview" }), h("div", { "data-screen": "elsewhere" })])).toEqual([]);
  });

  test("opens Lexicons where it has none", async () => {
    expect(await open([h("div", { "data-screen": "elsewhere" })])).toEqual(["/lexicons"]);
  });
});
