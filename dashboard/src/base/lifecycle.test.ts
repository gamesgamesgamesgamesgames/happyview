import { describe, expect, test } from "bun:test";
import { onPage } from "../core/dom/lifecycle";

describe("onPage", () => {
  test("sets up on each page load and cleans up before the next swap", () => {
    const page = new EventTarget();
    const seen: string[] = [];
    let signal: AbortSignal | undefined;
    onPage((s) => {
      signal = s;
      seen.push("setup");
      return () => seen.push("cleanup");
    }, page);
    page.dispatchEvent(new Event("astro:page-load"));
    const first = signal!;
    page.dispatchEvent(new Event("astro:before-swap"));
    page.dispatchEvent(new Event("astro:before-swap"));
    page.dispatchEvent(new Event("astro:page-load"));
    expect(seen).toEqual(["setup", "cleanup", "setup"]);
    expect([first.aborted, signal!.aborted]).toEqual([true, false]);
  });
});
