import { paintTheme, readTheme } from "./theme";

/** Attributes on <html> that scripts set at runtime. */
const KEPT = ["data-session"];

const isStyle = (node: Node): node is HTMLStyleElement | HTMLLinkElement =>
  node instanceof HTMLStyleElement || (node instanceof HTMLLinkElement && node.rel === "stylesheet");

/**
 * What the page sets at runtime and a ClientRouter swap would reset: its title, theme, and these
 * attributes, and the styles scripts add to the head, such as Monaco's, whose modules stay loaded.
 */
export function keepAcrossSwaps(): void {
  const added = new Set<HTMLStyleElement | HTMLLinkElement>();
  const note = (records: MutationRecord[]) => {
    for (const record of records) for (const node of record.addedNodes) if (isStyle(node)) added.add(node);
  };
  const watch = new MutationObserver(note);
  watch.observe(document.head, { childList: true });

  document.addEventListener("astro:before-swap", (event) => {
    const next = event.newDocument.documentElement;
    event.newDocument.title = document.title;
    paintTheme(readTheme(), next);
    for (const name of KEPT) {
      const value = document.documentElement.getAttribute(name);
      if (value !== null) next.setAttribute(name, value);
    }
    const swap = event.swap;
    event.swap = () => {
      note(watch.takeRecords());
      const kept = [...added].filter((el) => el.parentNode === document.head);
      added.clear();
      for (const el of kept) {
        added.add(el);
        el.remove();
      }
      swap();
      document.head.append(...kept);
      watch.takeRecords();
    };
  });
}
