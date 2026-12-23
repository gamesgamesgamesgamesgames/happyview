import { describe, expect, test } from "bun:test";
import type { AdminApi } from "../data/api";
import { h } from "../dom/h";
import { withDom } from "../testing/dom";
import { hosted } from "./instance";
import { onInstance } from "./instanceFrame";

withDom();

const view = (name: string, ...children: Node[]) => h("div", { "data-frame-view": name, hidden: true }, ...children);

function frame() {
  const state = () => h("div", { class: "hv-state" }, h("h2", { class: "hv-state-title" }), h("div", { class: "hv-state-body" }, h("p")));
  document.body.replaceChildren(
    h(
      "div",
      { "data-instance-frame": true },
      view("loading", h("p")),
      view("failed", state(), h("div", null, h("button", { "data-action": "frame-retry" }))),
      view("empty", state()),
      view("ready", h("div", { "data-screen": "test" })),
    ),
  );
}

const shown = () => [...document.querySelectorAll<HTMLElement>("[data-frame-view]")].filter((v) => !v.hidden).map((v) => v.dataset.frameView);
const api = {} as AdminApi;

describe("onInstance", () => {
  test("shows the host's states, sets the screen up once per instance, and stops it on the next swap", () => {
    const setups: string[] = [];
    const signals: AbortSignal[] = [];
    onInstance("[data-screen=test]", (_root, instance, signal) => {
      setups.push(instance.key);
      signals.push(signal);
    });
    frame();
    hosted.set({ status: "loading", label: "Loading project…" });
    document.dispatchEvent(new Event("astro:page-load"));
    expect(shown()).toEqual(["loading"]);
    expect(document.querySelector("[data-frame-view=loading] p")!.textContent).toBe("Loading project…");

    let retried = 0;
    hosted.set({ status: "failed", title: "Couldn't load this project", message: "Offline.", retry: () => retried++ });
    expect(shown()).toEqual(["failed"]);
    document.querySelector<HTMLButtonElement>("[data-action=frame-retry]")!.click();
    expect(retried).toBe(1);

    hosted.set({ status: "empty", title: "cartridge isn't running", body: "It can be managed once it's running again." });
    expect(document.querySelector("[data-frame-view=empty] .hv-state-title")!.textContent).toBe("cartridge isn't running");

    hosted.set({ status: "ready", instance: { key: "a", api, basePath: "/projects/cartridge" } });
    hosted.set({ status: "ready", instance: { key: "a", api, basePath: "/projects/cartridge" } });
    expect(shown()).toEqual(["ready"]);
    expect(setups).toEqual(["a"]);

    hosted.set({ status: "ready", instance: { key: "b", api, basePath: "/projects/cartridge" } });
    expect(setups).toEqual(["a", "b"]);
    expect(signals[0]!.aborted).toBe(true);

    document.dispatchEvent(new Event("astro:before-swap"));
    expect(signals[1]!.aborted).toBe(true);
    hosted.set({ status: "ready", instance: { key: "c", api, basePath: "/projects/cartridge" } });
    expect(setups).toEqual(["a", "b"]);
  });
});
