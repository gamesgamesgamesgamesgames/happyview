import { describe, expect, test } from "bun:test";
import { withDom } from "../testing/dom";

withDom();

const fresh = () => ({ status: "any", page: 0 });

describe("a list's memory", () => {
  test("lasts while its screen shows, and goes once another page has", async () => {
    const { listMemory } = await import("./listMemory");
    document.body.innerHTML = `<div data-screen="jobs"></div>`;
    const first = listMemory("[data-screen=jobs]", "jobs /a", fresh, { atList: true, signal: new AbortController().signal });
    first.state.status = "failed";
    document.dispatchEvent(new Event("astro:page-load"));
    expect(listMemory("[data-screen=jobs]", "jobs /a", fresh, { atList: false, signal: new AbortController().signal }).state.status).toBe("failed");
    expect(listMemory("[data-screen=jobs]", "jobs /b", fresh, { atList: false, signal: new AbortController().signal }).state.status).toBe("any");
    document.body.innerHTML = `<div data-screen="settings"></div>`;
    document.dispatchEvent(new Event("astro:page-load"));
    expect(listMemory("[data-screen=jobs]", "jobs /a", fresh, { atList: true, signal: new AbortController().signal }).state.status).toBe("any");
  });

  test("gives back the scroll the list's own address was left at, once it has drawn", async () => {
    const { listMemory } = await import("./listMemory");
    document.body.innerHTML = `<div data-screen="logs"></div>`;
    const scroller = document.scrollingElement!;
    const leaving = new AbortController();
    listMemory("[data-screen=logs]", "logs", fresh, { atList: true, signal: leaving.signal });
    scroller.scrollTop = 420;
    document.dispatchEvent(new Event("astro:before-preparation"));
    leaving.abort();
    scroller.scrollTop = 0;
    const sheet = listMemory("[data-screen=logs]", "logs", fresh, { atList: false, signal: new AbortController().signal });
    document.dispatchEvent(new Event("astro:before-preparation"));
    sheet.drawn();
    expect(scroller.scrollTop).toBe(420);
    scroller.scrollTop = 10;
    sheet.drawn();
    expect(scroller.scrollTop).toBe(10);
  });
});
