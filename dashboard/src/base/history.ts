/**
 * The router's hold on the tab's history (Trezy, Dec 2; reviews, Dec 2–3).
 * ClientRouter makes the moves and numbers its entries (`index`), so Back or
 * Forward over a form with unsaved changes is undone by the same distance
 * and, if the reader agrees, redone, without adding entries. Kept apart from
 * Astro so it can be tested against a fake window.
 */

/** What a history entry holds: ClientRouter's place for it, and the page it was opened from. */
export type Entry = { from?: string; index?: number };

/**
 * Something that may hold up leaving the page: given where a navigation goes
 * (or nothing, for an action like signing out) and how to carry on, it
 * returns true to hold it, and calls `proceed` itself once the reader agrees.
 */
export type NavigationBlocker = (to: string | null, proceed: () => void) => boolean;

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

  // The URL showing and its place. Routes render from `shown`, not the
  // address bar, so nothing renders a move until its page has swapped in.
  let shown = href();
  let place = entry().index ?? 0;
  let blocker: NavigationBlocker | null = null;
  // The place a held move is being undone to: every popstate before it is passed over.
  let undoingTo: number | null = null;
  let settle: ReturnType<typeof setTimeout> | undefined;

  const checkSoon = (ms: number) => {
    clearTimeout(settle);
    settle = setTimeout(() => {
      const at = entry().index;
      if (undoingTo === null || at === undefined) return;
      if (at === undoingTo) undoingTo = null;
      else win.history.go(undoingTo - at);
    }, ms);
  };

  win.addEventListener(
    "popstate",
    (event) => {
      const to = href();
      const now = entry().index;
      if (undoingTo !== null) {
        event.stopImmediatePropagation();
        if (now === undoingTo) {
          undoingTo = null;
          clearTimeout(settle);
          return;
        }
        // Another move landed first (a quick second Back): once the moves
        // in flight have landed, step back to the page from wherever it is.
        checkSoon(50);
        return;
      }
      if (now === undefined) {
        // A #fragment entry ClientRouter didn't make: the same page.
        if (to === shown) return;
        // An entry from outside the router, at an unknown distance: held by
        // putting the page back on top (review, Dec 3), or else loaded as a new entry.
        event.stopImmediatePropagation();
        const target = to;
        const held = blocker?.(target, () => {
          blocker = null;
          transition(target, { replace: false, from: shown });
        });
        transition(held ? shown : target, { replace: false, from: held ? target : shown });
        return;
      }
      // Back where it was: nothing changed.
      if (to === shown && now === place) return;
      const distance = now - place;
      if (blocker && distance !== 0) {
        const held = blocker(to, () => {
          blocker = null;
          win.history.go(distance);
        });
        if (held) {
          event.stopImmediatePropagation();
          undoingTo = place;
          win.history.go(-distance);
          // And if that move is lost (a second Back that left the page was refused, say), again.
          checkSoon(300);
          return;
        }
      }
      place = now;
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
    setBlocker(next: NavigationBlocker | null) {
      blocker = next;
    },
    blocker: () => blocker,
    /** ClientRouter has swapped a page in and written its entry. */
    swapped(): void {
      shown = href();
      place = entry().index ?? place;
      notify();
    },
    /**
     * `replace` is for redirects: a URL the reader never meant to stop at must
     * not be left in history. `force` goes past a held form (a redirect after
     * the action that ended it). A replace within the page (a filter in the
     * query) changes only the address, so nothing is fetched or swapped.
     */
    navigate(to: string, options: { replace?: boolean; force?: boolean } = {}): void {
      if (to === shown) return;
      if (!options.force && blocker && blocker(to, () => this.navigate(to, { ...options, force: true }))) return;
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
