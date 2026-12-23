import { createHistory, type HistoryWindow, type Transition } from "./history";

const transition: Transition = (to, { replace, from }) => {
  void import("astro:transitions/client").then(({ navigate }) =>
    navigate(to, { history: replace ? "replace" : "push", state: { from } }),
  );
};

/**
 * The tab's history, held while a form has unsaved changes (history.ts). The
 * page loads this before ClientRouter, so its popstate listener runs first:
 * listeners on `window` run in the order they were added, capture or not.
 */
export const tab = typeof window === "undefined" ? null : createHistory(window as unknown as HistoryWindow, transition);

if (tab) {
  document.addEventListener("astro:after-swap", () => tab.swapped());
  // A plain link out of a held form asks first, like the router's own.
  document.addEventListener(
    "click",
    (event) => {
      if (!tab.blocker() || event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
      const link = event.target instanceof Element ? event.target.closest("a[href]") : null;
      if (!(link instanceof HTMLAnchorElement) || link.target || link.hasAttribute("download") || link.origin !== location.origin) return;
      if (link.hash && link.pathname === location.pathname) return;
      event.preventDefault();
      tab.navigate(link.pathname + link.search);
    },
    true,
  );
}
