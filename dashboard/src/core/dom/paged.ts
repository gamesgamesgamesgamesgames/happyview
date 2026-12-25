import type { ListPage, ListPageQuery } from "../data/api";
import { button, h } from "./h";
import { resource, type Loaded, type Resource } from "./resource";

/** Rows per page when the instance pages a list (its own ceiling is 500). */
export const LIST_PAGE = 500;

type PageQuery = { limit?: number; cursor?: string };

export type PagedList<T, Q extends PageQuery = ListPageQuery> = {
  get(): Loaded<T[]>;
  reload(): void;
  /** Puts a new search, filter, or sort in; it's asked for a moment later. */
  ask(query: Q): void;
  paged(): boolean;
  empty(): boolean;
  cursor(): string | null;
  loadingMore(): boolean;
  moreError(): string | undefined;
  loadMore(): Promise<void>;
};

/**
 * usePagedList (HAP-623) for DOM screens: the first page decides. All of
 * it fits: the screen searches, filters, and sorts it itself. More than a
 * page: the instance does, a page at a time, with Load more.
 */
export function pagedList<T, Q extends PageQuery = ListPageQuery>(
  load: (query: Q) => Promise<ListPage<T>>,
  query: NoInfer<Q>,
  changed: () => void,
  signal: AbortSignal,
  keep?: { basePath: string; key: string },
  size = LIST_PAGE,
): PagedList<T, Q> {
  let asked = query;
  let wanted = JSON.stringify(query);
  let timer: ReturnType<typeof setTimeout> | undefined;
  let server: Resource<ListPage<T>> | undefined;
  let serverRun: AbortController | undefined;
  let more: { items: T[]; cursor: string | null; loading?: boolean; error?: string } | undefined;
  /** Moves on each reload and new query, so a Load more asked before one is dropped. */
  let generation = 0;
  signal.addEventListener("abort", () => clearTimeout(timer));

  const isPaged = () => {
    const state = first.get();
    return state.status === "ready" && state.data.cursor !== null;
  };
  const ask = () => {
    serverRun?.abort();
    serverRun = new AbortController();
    const mine = serverRun.signal;
    signal.addEventListener("abort", () => serverRun?.abort(), { signal: mine });
    more = undefined;
    generation += 1;
    const now = asked;
    server = resource(() => load({ ...now, limit: size }), changed, mine);
  };
  const first = resource(
    () => load({ limit: size } as Q),
    () => {
      if (isPaged() && !server) ask();
      changed();
    },
    signal,
    keep,
  );
  if (isPaged()) ask();

  const current = (): Loaded<ListPage<T>> => (isPaged() && server ? server.get() : first.get());
  const cursor = () => {
    if (!isPaged()) return null;
    if (more) return more.cursor;
    const state = server?.get();
    return state?.status === "ready" ? state.data.cursor : null;
  };

  return {
    get() {
      const state = current();
      if (state.status !== "ready") return state;
      return { ...state, data: more ? [...state.data.items, ...more.items] : state.data.items };
    },
    reload() {
      more = undefined;
      generation += 1;
      first.reload();
      server?.reload();
    },
    ask(next) {
      const key = JSON.stringify(next);
      if (key === wanted) return;
      wanted = key;
      clearTimeout(timer);
      timer = setTimeout(() => {
        asked = next;
        if (isPaged()) {
          ask();
          changed();
        }
      }, 300);
    },
    paged: isPaged,
    empty() {
      const state = first.get();
      return state.status === "ready" && state.data.items.length === 0;
    },
    cursor,
    loadingMore: () => Boolean(more?.loading),
    moreError: () => more?.error,
    async loadMore() {
      const from = cursor();
      if (!from || more?.loading) return;
      const sofar = more?.items ?? [];
      const mine = generation;
      more = { items: sofar, cursor: from, loading: true };
      changed();
      try {
        const page = await load({ ...asked, limit: size, cursor: from });
        if (signal.aborted || mine !== generation) return;
        more = { items: [...sofar, ...page.items], cursor: page.cursor };
      } catch (cause) {
        if (signal.aborted || mine !== generation) return;
        more = { items: sofar, cursor: from, error: cause instanceof Error ? cause.message : "Couldn't load more." };
      }
      changed();
    },
  };
}

/** A paged list's Load more, and what went wrong with the last one. */
export function loadMore(list: Pick<PagedList<unknown>, "paged" | "cursor" | "moreError" | "loadingMore" | "loadMore">, keep: string): Node | false {
  if (!list.paged() || !list.cursor()) return false;
  const error = list.moreError();
  return h(
    "div",
    { class: "hv-more" },
    error && h("p", { class: "hv-error", role: "alert" }, error),
    button({ disabled: list.loadingMore(), "data-keep": keep, onclick: () => void list.loadMore() }, list.loadingMore() ? "Loading…" : "Load more"),
  );
}
