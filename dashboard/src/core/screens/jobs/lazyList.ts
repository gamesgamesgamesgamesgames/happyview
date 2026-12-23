import { button, h, loading, redraw, type Child } from "../../dom/h";

export type LazyPage<T> = { items: T[]; cursor: string | null };

/**
 * A list in a disclosure, read when it's first opened and a page at a time
 * after that. The element is kept across redraws, so an open list stays
 * open with what it loaded; `reset` forgets it, and reads again if open.
 */
export function lazyList<T>({
  summary,
  load,
  row,
  empty,
  note,
  signal,
}: {
  summary: Child;
  load: (cursor?: string) => Promise<LazyPage<T>>;
  row: (item: T) => Child;
  empty: string;
  note?: () => Child;
  signal: AbortSignal;
}): { element: HTMLDetailsElement; summarise: (text: Child) => void; reset: () => void } {
  const head = h("summary", null, summary);
  const body = h("div", { class: "hv-lazy-list" });
  const element = h("details", { class: "hv-disclosure" }, head, body);
  let items: T[] = [];
  let cursor: string | null = null;
  let state: "idle" | "loading" | "ready" | "error" = "idle";
  let more: "idle" | "loading" | "error" = "idle";
  let asked = 0;

  const draw = () => {
    if (state === "idle") return redraw(body, null);
    if (state === "loading") return redraw(body, h("p", { class: "hv-sub", role: "status" }, "Loading…"));
    if (state === "error") return redraw(body, h("div", { class: "hv-inline", role: "alert" }, h("p", { class: "hv-muted" }, "Couldn't load these."), button({ size: "sm", onclick: () => read() }, "Try again")));
    const next = cursor && button({ variant: "ghost", size: "sm", "data-keep": "lazy-more", onclick: () => more !== "loading" && read(cursor!) }, more === "error" ? "Couldn't load more. Try again" : "Load more");
    if (next && more === "loading") loading(next, true);
    redraw(body, [note?.(), items.length === 0 ? h("p", { class: "hv-sub" }, empty) : h("ul", { class: "hv-plain-list" }, items.map((item) => h("li", null, row(item)))), next]);
  };

  const read = (from?: string) => {
    const mine = ++asked;
    if (from) more = "loading";
    else state = "loading";
    draw();
    load(from).then(
      (page) => {
        if (mine !== asked || signal.aborted) return;
        items = from ? [...items, ...page.items] : page.items;
        cursor = page.cursor;
        state = "ready";
        more = "idle";
        draw();
      },
      () => {
        if (mine !== asked || signal.aborted) return;
        if (from) more = "error";
        else state = "error";
        draw();
      },
    );
  };

  element.addEventListener("toggle", () => element.open && state === "idle" && read(), { signal });
  return {
    element,
    summarise: (text) => redraw(head, text),
    reset: () => {
      asked++;
      items = [];
      cursor = null;
      state = "idle";
      more = "idle";
      if (element.open) read();
      else draw();
    },
  };
}
