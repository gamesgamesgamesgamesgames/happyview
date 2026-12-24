type Entry<T> = { screen: string; state: T; scroll: number; restored: boolean };

const kept = new Map<string, Entry<unknown>>();
if (typeof document !== "undefined") {
  document.addEventListener("astro:page-load", () => {
    for (const [key, entry] of kept) if (!document.querySelector(entry.screen)) kept.delete(key);
  });
}

/**
 * A list's filters and page, and how far down it was scrolled, kept while
 * pages showing `screen` follow one another (a row's sheet opening and
 * closing at its own address), and forgotten once another page shows. The
 * scroll is taken when the list's own address is left, and given back once
 * the list has drawn.
 */
export function listMemory<T extends object>(
  screen: string,
  key: string,
  fresh: () => T,
  { atList, signal }: { atList: boolean; signal: AbortSignal },
): { state: T; drawn: () => void } {
  let entry = kept.get(key) as Entry<T> | undefined;
  if (!entry) kept.set(key, (entry = { screen, state: fresh(), scroll: 0, restored: true }));
  const held = entry;
  held.restored = held.scroll === 0;
  if (atList) {
    const take = () => (held.scroll = document.scrollingElement?.scrollTop ?? 0);
    document.addEventListener("astro:before-preparation", take, { signal });
  }
  return {
    state: held.state,
    drawn: () => {
      if (held.restored) return;
      held.restored = true;
      document.scrollingElement?.scrollTo({ top: held.scroll });
    },
  };
}
