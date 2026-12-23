/**
 * The tab's history under ClientRouter, which makes the moves and numbers its
 * entries (`index`). The DS guard holds Back and Forward over unsaved changes.
 * Kept apart from Astro so it can be tested against a fake window.
 */

/** What a history entry holds: ClientRouter's place for it, and the page it was opened from. */
export type Entry = { from?: string; index?: number };

/** A ClientRouter navigation. It writes the entry, with `from`, before the page swaps in. */
export type Transition = (to: string, options: { replace: boolean; from?: string }) => void;

/** The parts of `window` the router uses. */
export type HistoryWindow = {
  location: { pathname: string; search: string };
  history: {
    readonly state: unknown;
    replaceState(state: unknown, unused: string, url?: string): void;
    go(delta: number): void;
  };
  addEventListener(type: "popstate", listener: (event: { stopImmediatePropagation(): void }) => void, capture: boolean): void;
};

const pathOf = (href: string) => href.split("?")[0];

export function createHistory(win: HistoryWindow, transition: Transition) {
  const listeners = new Set<() => void>();
  const entry = (): Entry => (win.history.state as Entry | null) ?? {};
  const href = () => win.location.pathname + win.location.search;
  const notify = () => {
    for (const listener of listeners) listener();
  };

  // The URL showing. Routes render from `shown`, not the address bar, so
  // nothing renders a move until its page has swapped in.
  let shown = href();

  win.addEventListener(
    "popstate",
    (event) => {
      const to = href();
      // ClientRouter's own entry, or a #fragment entry on the same page.
      if (entry().index !== undefined || to === shown) return;
      // An entry from outside the router: loaded as a new entry.
      event.stopImmediatePropagation();
      transition(to, { replace: false, from: shown });
    },
    true,
  );

  return {
    subscribe(listener: () => void): () => void {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    snapshot: () => shown,
    from: () => entry().from,
    /** ClientRouter has swapped a page in and written its entry. */
    swapped(): void {
      shown = href();
      notify();
    },
    /**
     * `replace` is for redirects: a URL the reader never meant to stop at must
     * not be left in history. A replace within the page (a filter in the
     * query) changes only the address, so nothing is fetched or swapped.
     */
    navigate(to: string, options: { replace?: boolean } = {}): void {
      if (to === shown) return;
      if (options.replace && pathOf(to) === pathOf(shown)) {
        win.history.replaceState(win.history.state, "", to);
        shown = to;
        notify();
        return;
      }
      transition(to, options.replace ? { replace: true, from: entry().from } : { replace: false, from: shown });
    },
    back: () => win.history.go(-1),
  };
}
