/**
 * Section tabs drawn at build time (the design system's Tabs) with paths
 * below where core is mounted: each link gets the instance's base, and the
 * one at `current` gets `aria-current`.
 */
export function tabNav(nav: Element, basePath: string, current: string): void {
  for (const link of nav.querySelectorAll<HTMLAnchorElement>("a.hv-tab")) {
    link.dataset.path ??= link.getAttribute("href") ?? "";
    link.href = `${basePath}${link.dataset.path}`;
    if (link.dataset.path === current) link.setAttribute("aria-current", "page");
    else link.removeAttribute("aria-current");
  }
}

/**
 * A tabbed screen's page (PageHeader, Tabs, a `[data-panel]` per tab): the
 * panel for `tab`, at `path`, or, with no tab, "There's nothing at this
 * address" in their place.
 */
export function showTab(root: HTMLElement, basePath: string, tab: string | null, path: string): HTMLElement | null {
  root.querySelector<HTMLElement>("[data-slot=not-found]")!.hidden = tab !== null;
  root.querySelector<HTMLElement>(".hv-page-header")!.hidden = tab === null;
  root.querySelector<HTMLElement>("[data-slot=body]")!.hidden = tab === null;
  if (tab === null) return null;
  tabNav(root.querySelector("[data-tabs]")!, basePath, path);
  for (const panel of root.querySelectorAll<HTMLElement>("[data-panel]")) panel.hidden = panel.dataset.panel !== tab;
  return root.querySelector<HTMLElement>(`[data-panel="${tab}"]`);
}
