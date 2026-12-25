import { createHistory, type HistoryWindow, type Transition } from "./history";

const transition: Transition = (to, { replace, from }) => {
  void import("astro:transitions/client").then(({ navigate }) =>
    navigate(to, { history: replace ? "replace" : "push", state: { from } }),
  );
};

/** The tab's history (history.ts). The page loads this before ClientRouter, so its popstate listener runs first. */
export const tab = typeof window === "undefined" ? null : createHistory(window as unknown as HistoryWindow, transition);

if (tab) document.addEventListener("astro:after-swap", () => tab.swapped());
