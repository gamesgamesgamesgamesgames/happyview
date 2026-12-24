import { describe, expect, test } from "bun:test";
import type { ListPageQuery } from "../data/api";
import { withDom } from "../testing/dom";
import { loadMore, pagedList } from "./paged";

withDom();

const wait = (ms = 0) => new Promise((done) => setTimeout(done, ms));

describe("pagedList", () => {
  test("a list that fits on one page is all here, and asks the instance nothing more", async () => {
    const asked: ListPageQuery[] = [];
    const list = pagedList(async (q) => (asked.push(q), { items: [1, 2, 3], cursor: null }), {}, () => {}, new AbortController().signal);
    await wait();
    expect(list.get()).toMatchObject({ status: "ready", data: [1, 2, 3] });
    list.ask({ q: "x" });
    await wait(350);
    expect(asked).toEqual([{ limit: 500 }]);
    expect(list.paged()).toBe(false);
    expect(loadMore(list, "more")).toBe(false);
  });

  test("past a page, the instance searches, and Load more adds the next page", async () => {
    const asked: ListPageQuery[] = [];
    const list = pagedList(
      async (q) => {
        asked.push(q);
        if (q.cursor) return { items: ["c"], cursor: null };
        return q.q ? { items: [`match ${q.q}`], cursor: "next" } : { items: ["a", "b"], cursor: "next" };
      },
      {},
      () => {},
      new AbortController().signal,
      undefined,
      2,
    );
    await wait();
    await wait();
    expect(list.paged()).toBe(true);
    expect(list.get()).toMatchObject({ data: ["a", "b"] });
    list.ask({ q: "x" });
    await wait(350);
    expect(list.get()).toMatchObject({ data: ["match x"] });
    await list.loadMore();
    expect(list.get()).toMatchObject({ data: ["match x", "c"] });
    expect(list.cursor()).toBeNull();
    expect(asked.at(-1)).toEqual({ q: "x", limit: 2, cursor: "next" });
  });

  test("an empty first page says so", async () => {
    const list = pagedList(async () => ({ items: [], cursor: null }), {}, () => {}, new AbortController().signal);
    await wait();
    expect(list.empty()).toBe(true);
  });

  test("a Load more still out when the list reloads adds nothing to it", async () => {
    let release: (page: { items: string[]; cursor: string | null }) => void = () => {};
    const list = pagedList(
      (q): Promise<{ items: string[]; cursor: string | null }> => (q.cursor ? new Promise((done) => (release = done)) : Promise.resolve({ items: ["a", "b"], cursor: "next" })),
      {},
      () => {},
      new AbortController().signal,
      undefined,
      2,
    );
    await wait();
    await wait();
    const loading = list.loadMore();
    list.reload();
    await wait();
    release({ items: ["stale"], cursor: null });
    await loading;
    expect(list.get()).toMatchObject({ data: ["a", "b"] });
    expect(list.cursor()).toBe("next");
  });
});
