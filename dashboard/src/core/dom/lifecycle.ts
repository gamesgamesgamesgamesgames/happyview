/** Whether this page's astro:page-load has fired, for a script that runs after it (one held by boot.ts's top-level await). */
let loaded = typeof document !== "undefined" && document.readyState === "complete" && !document.documentElement.hasAttribute("data-astro-transition");
if (typeof document !== "undefined") {
  document.addEventListener("astro:page-load", () => (loaded = true));
  document.addEventListener("astro:before-swap", () => (loaded = false));
}

/**
 * A page script's setup, run on every page load, soft or hard, and undone
 * before the next page swaps in. `signal` aborts then too, so fetches and
 * listeners passed it stop with the page.
 */
export function onPage(setup: (signal: AbortSignal) => void | (() => void), target: EventTarget = document): void {
  let controller: AbortController | undefined;
  let cleanup: void | (() => void);
  const start = () => {
    controller = new AbortController();
    cleanup = setup(controller.signal);
  };
  target.addEventListener("astro:page-load", start);
  target.addEventListener("astro:before-swap", () => {
    controller?.abort();
    cleanup?.();
    controller = undefined;
    cleanup = undefined;
  });
  if (loaded && typeof document !== "undefined" && target === document) start();
}
