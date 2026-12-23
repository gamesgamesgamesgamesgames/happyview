import { describe, expect, test } from "bun:test";
import { createHistory, type HistoryWindow, type Transition } from "./history";

/**
 * A tab's history under ClientRouter: entries it numbers, a page that swaps
 * in a tick after each move, and popstate after each traversal, a tick later
 * as browsers do. ClientRouter's own popstate listener runs last.
 */
function fakeTab(start = "/a", state: unknown = { index: 0 }) {
  const entries: { url: string; state: unknown }[] = [{ url: start, state }];
  let at = 0;
  const pops: ((event: { stopImmediatePropagation(): void }) => void)[] = [];
  const seen: string[] = [];
  const transitions: { to: string; replace: boolean }[] = [];
  let router: ReturnType<typeof createHistory> | undefined;
  const index = () => (entries[at]!.state as { index?: number } | null)?.index ?? 0;
  const win: HistoryWindow = {
    location: {
      get pathname() {
        return entries[at]!.url.split("?")[0]!;
      },
      get search() {
        const q = entries[at]!.url.split("?")[1];
        return q ? `?${q}` : "";
      },
    },
    history: {
      get state() {
        return entries[at]!.state;
      },
      replaceState(s, _u, url) {
        entries[at] = { url: url ?? entries[at]!.url, state: s };
      },
      go(delta) {
        setTimeout(() => {
          const next = at + delta;
          if (next < 0 || next >= entries.length) return;
          at = next;
          let stopped = false;
          for (const pop of pops) {
            pop({ stopImmediatePropagation: () => (stopped = true) });
            if (stopped) break;
          }
          if (!stopped) {
            seen.push(entries[at]!.url);
            setTimeout(() => router?.swapped(), 1);
          }
        }, 1);
      },
    },
    addEventListener: (_t, listener) => pops.push(listener),
  };
  const transition: Transition = (to, { replace, from }) => {
    transitions.push({ to, replace });
    setTimeout(() => {
      if (replace) entries[at] = { url: to, state: { from, index: index() } };
      else {
        const next = index() + 1;
        entries.splice(at + 1);
        entries.push({ url: to, state: { from, index: next } });
        at++;
      }
      router?.swapped();
    }, 1);
  };
  const create = () => (router = createHistory(win, transition));
  const settle = () => new Promise((r) => setTimeout(r, 120));
  return { win, create, entries, at: () => at, url: () => entries[at]!.url, seen, transitions, settle };
}

/** A form that holds every move, and what it was asked about. */
function holding(router: ReturnType<typeof createHistory>) {
  const asked: { to: string | null; proceed: () => void }[] = [];
  router.setBlocker((to, proceed) => {
    asked.push({ to, proceed });
    return true;
  });
  return asked;
}

describe("the router's history (review, Dec 3)", () => {
  const tick = () => new Promise((r) => setTimeout(r, 5));
  async function visit(router: ReturnType<typeof createHistory>, ...paths: string[]) {
    for (const path of paths) {
      router.navigate(path);
      await tick();
    }
  }

  test("a move renders once its page has swapped in, and a reload keeps its place", async () => {
    const tab = fakeTab("/a", { index: 4 });
    const router = tab.create();
    router.navigate("/b");
    expect(router.snapshot()).toBe("/a");
    await tick();
    expect(router.snapshot()).toBe("/b");
    expect(tab.entries[1]!.state).toEqual({ from: "/a", index: 5 });
    expect(router.from()).toBe("/a");
  });

  test("a replace within the page only changes the address; a redirect elsewhere keeps the entry's place and opener", async () => {
    const tab = fakeTab();
    const router = tab.create();
    await visit(router, "/logs");
    router.navigate("/logs?level=error", { replace: true });
    expect([router.snapshot(), tab.entries.length, tab.transitions.length]).toEqual(["/logs?level=error", 2, 1]);
    expect(tab.entries[1]!.state).toEqual({ from: "/a", index: 1 });
    router.navigate("/elsewhere", { replace: true });
    await tick();
    expect([router.snapshot(), tab.entries.length]).toEqual(["/elsewhere", 2]);
    expect(tab.entries[1]!.state).toEqual({ from: "/a", index: 1 });
  });

  test("Back over a held form is undone, then redone on Discard, adding no entries", async () => {
    const tab = fakeTab();
    const router = tab.create();
    await visit(router, "/b", "/form");
    const asked = holding(router);
    tab.win.history.go(-1);
    await tab.settle();
    expect(asked.map((a) => a.to)).toEqual(["/b"]);
    expect([tab.url(), router.snapshot(), tab.entries.length, tab.seen]).toEqual(["/form", "/form", 3, []]);
    asked[0]!.proceed();
    await tab.settle();
    expect([tab.url(), router.snapshot(), tab.entries.length]).toEqual(["/b", "/b", 3]);
  });

  test("Forward and go(-2) move by their own distance", async () => {
    const tab = fakeTab();
    const router = tab.create();
    await visit(router, "/b", "/c");
    tab.win.history.go(-2);
    await tab.settle();
    expect(router.snapshot()).toBe("/a");
    const asked = holding(router);
    tab.win.history.go(2);
    await tab.settle();
    expect([tab.url(), asked[0]!.to]).toEqual(["/a", "/c"]);
    asked[0]!.proceed();
    await tab.settle();
    expect(tab.url()).toBe("/c");
  });

  test("a quick second Back while one is held still ends on the form", async () => {
    const tab = fakeTab();
    const router = tab.create();
    await visit(router, "/b", "/c", "/form");
    holding(router);
    tab.win.history.go(-1);
    tab.win.history.go(-1);
    await tab.settle();
    await tab.settle();
    expect([tab.url(), router.snapshot()]).toEqual(["/form", "/form"]);
  });

  test("a #fragment entry stays on the page; an entry from outside the router is held by putting the page back on top", async () => {
    const tab = fakeTab();
    const router = tab.create();
    await visit(router, "/form");
    tab.entries.push({ url: "/form", state: null });
    tab.win.history.go(1);
    await tab.settle();
    expect([router.snapshot(), tab.transitions.length]).toEqual(["/form", 1]);
    tab.entries[1] = { url: "/elsewhere", state: {} };
    const asked = holding(router);
    tab.win.history.go(-1);
    await tab.settle();
    expect(asked.map((a) => a.to)).toEqual(["/elsewhere"]);
    expect([tab.url(), router.snapshot(), tab.transitions.at(-1)]).toEqual(["/form", "/form", { to: "/form", replace: false }]);
  });

  test("render reads the router's page, not the address bar, while a move is undone", async () => {
    const tab = fakeTab();
    const router = tab.create();
    await visit(router, "/form");
    holding(router);
    tab.win.history.go(-1);
    await new Promise((r) => setTimeout(r, 2));
    expect(router.snapshot()).toBe("/form");
  });
});
