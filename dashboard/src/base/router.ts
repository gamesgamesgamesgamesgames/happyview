/**
 * A handful of flat routes, no nesting, no loaders. Pages change through
 * Astro's ClientRouter (navigation.ts); this keeps the hold on history.
 */

import type { NavigationBlocker } from "./history";
import { tab } from "./navigation";
import type { CoreHost } from "../core/dom/host";

export type { NavigationBlocker };

export function splitHref(href: string): { path: string; search: string } {
  const index = href.indexOf("?");
  if (index === -1) return { path: href, search: "" };
  return { path: href.slice(0, index), search: href.slice(index + 1) };
}

export function setNavigationBlocker(next: NavigationBlocker | null): void {
  tab?.setBlocker(next);
}

/**
 * Close something opened over `to` (a detail sheet): Back, when this page was
 * opened from there, so Back afterwards doesn't reopen it; otherwise a
 * replace, for a sheet reached by a link from elsewhere (review, Dec 2).
 */
export function returnTo(to: string): void {
  const from = tab?.from();
  if (from !== undefined && splitHref(from).path === splitHref(to).path) tab?.back();
  else navigate(to, { replace: true });
}

/** Core's host on this router, with the dashboard's own links in plain words. */
export const routerHost = (linkify?: CoreHost["linkify"]): CoreHost => ({
  navigate,
  returnTo,
  setBlocker: (blocker) => tab?.setBlocker(blocker),
  blocker: () => tab?.blocker() ?? null,
  linkify,
});

/** Run something that leaves the page (sign out, say), unless a form holds it until the reader agrees. */
export function whenFree(action: () => void): void {
  const blocker = tab?.blocker();
  if (blocker && blocker(null, action)) return;
  action();
}

export function subscribe(listener: () => void): () => void {
  return tab ? tab.subscribe(listener) : () => {};
}

export function snapshot(): string {
  return tab ? tab.snapshot() : "/";
}

export function navigate(to: string, options: { replace?: boolean; force?: boolean } = {}): void {
  tab?.navigate(to, options);
}

/**
 * Match a path against a pattern whose segments are literals or `:name`.
 * Returns the captured parameters, or null when the path does not fit. A
 * trailing slash is ignored, and a parameter never matches an empty segment.
 */
export function matchPath(
  pattern: string,
  path: string,
): Record<string, string> | null {
  const want = segments(pattern);
  const have = segments(path);
  if (want.length !== have.length) return null;

  const params: Record<string, string> = {};
  for (let i = 0; i < want.length; i++) {
    const w = want[i]!;
    const h = have[i]!;
    if (w.startsWith(":")) {
      let value: string;
      try {
        value = decodeURIComponent(h);
      } catch {
        return null;
      }
      params[w.slice(1)] = value;
    } else if (w !== h) {
      return null;
    }
  }
  return params;
}

function segments(path: string): string[] {
  return path.split("/").filter(Boolean);
}
