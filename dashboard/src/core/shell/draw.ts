import { DEFAULT_NAV_KEY, icon } from "@happyview/design-system/behaviors";
import { h, redraw } from "../dom/h";
import { currentItem, type NavIcon, type ShellNavGroup, type ShellNavItem } from "./nav";
import type { Crumb } from "./trail";

/** A nav icon as the design system's Icon draws it: its own glyph, or a host's in the same frame. */
export function navGlyph(glyph: NavIcon): SVGSVGElement {
  if (typeof glyph === "string") return icon({ grid: 24, name: glyph });
  const svg = icon({ grid: 24, name: "menu" });
  svg.innerHTML = glyph.svg;
  return svg;
}

function collapsed(): string[] {
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(DEFAULT_NAV_KEY) ?? "[]");
    return Array.isArray(parsed) ? parsed.filter((name): name is string => typeof name === "string") : [];
  } catch {
    return [];
  }
}

function classed(glyph: SVGSVGElement, name: string): SVGSVGElement {
  glyph.classList.add(name);
  return glyph;
}

const newTab = () => [classed(icon({ grid: 24, name: "external" }), "hv-nav-trailing"), h("span", { class: "hv-visually-hidden" }, "(opens in a new tab)")];

function item({ title, icon: glyph, to, href, needs, badge }: ShellNavItem, current?: string): HTMLLIElement {
  const label = [
    navGlyph(glyph),
    h("span", null, title),
    badge && [
      h("span", { class: `hv-badge hv-badge--${badge.tone} hv-nav-trailing`, "aria-hidden": "true" }, badge.text),
      h("span", { class: "hv-visually-hidden" }, `, ${badge.label}`),
    ],
  ];
  const li = { "data-needs": needs };
  if (href) {
    return h("li", li, h("a", { class: "hv-nav-item", href, target: "_blank", rel: "noreferrer" }, label, newTab()));
  }
  if (!to) return h("li", li, h("span", { class: "hv-nav-item", "aria-disabled": "true" }, label, h("span", { class: "hv-nav-soon" }, "Soon")));
  return h("li", li, h("a", { class: "hv-nav-item", href: to, "data-keep": `nav ${to}`, "aria-current": to === current ? "page" : undefined }, label));
}

function group({ id, label, items, collapsible, headless }: ShellNavGroup, current: string | undefined, folded: string[]): HTMLDivElement {
  const listId = `hv-nav-${id}`;
  const open = !(collapsible && folded.includes(id));
  const heading = collapsible
    ? h(
        "div",
        { class: "hv-nav-group-heading", id: `${listId}-label` },
        h(
          "button",
          { type: "button", class: "hv-nav-group-toggle", "aria-expanded": String(open), "aria-controls": listId, "data-hv-nav-group": id, "data-keep": `nav-group ${id}` },
          h("span", null, label),
          classed(icon({ grid: 24, name: "chevron-down" }), "hv-nav-group-chevron"),
        ),
      )
    : h("div", { id: `${listId}-label`, class: headless ? "hv-visually-hidden" : "hv-nav-group-heading hv-nav-group-label" }, label);
  return h(
    "div",
    { class: "hv-nav-group" },
    heading,
    h("ul", { id: listId, class: "hv-nav-list", "aria-labelledby": `${listId}-label`, hidden: !open }, items.map((i) => item(i, current))),
  );
}

export type NavTop = { leading?: ShellNavItem[]; docs?: string; links?: ShellNavItem[] };

/**
 * The sidebar's links into `nav` (a design system Sidebar's `[data-hv-nav]`):
 * the way back and Docs above, then the groups, the one the page sits on or
 * under current. Only the current item changes while the groups don't.
 */
export function drawNav(nav: HTMLElement, groups: ShellNavGroup[], path: string, { leading = [], docs, links = [] }: NavTop = {}): void {
  const current = currentItem(groups, path);
  const shape = JSON.stringify([groups, leading, docs, links]);
  if (nav.dataset.shape === shape) {
    for (const link of nav.querySelectorAll<HTMLAnchorElement>("a.hv-nav-item[data-keep]")) {
      if (link.dataset.keep === `nav ${current}`) link.setAttribute("aria-current", "page");
      else link.removeAttribute("aria-current");
    }
    return;
  }
  nav.dataset.shape = shape;
  const top = [
    ...leading.map((i) => item(i)),
    docs && h("li", null, h("a", { class: "hv-nav-item", href: docs, target: "_blank", rel: "noreferrer" }, navGlyph("book"), h("span", null, "Docs"), newTab())),
    ...links.map((i) => item(i)),
  ].filter((li): li is HTMLLIElement => !!li);
  const folded = collapsed();
  redraw(nav, [top.length > 0 && h("ul", { class: "hv-nav-list hv-nav-list--top" }, top), groups.map((g) => group(g, current, folded))]);
}

/** The top bar's breadcrumb into its `<nav class="hv-breadcrumb">`: links up the trail, the page last. */
export function drawCrumbs(nav: HTMLElement, crumbs: readonly Crumb[]): void {
  const shape = JSON.stringify(crumbs);
  if (nav.dataset.shape === shape) return;
  nav.dataset.shape = shape;
  redraw(
    nav,
    h(
      "ol",
      null,
      crumbs.map((crumb, i) => {
        const last = i === crumbs.length - 1;
        const label = crumb.mono ? h("span", { class: "hv-mono" }, crumb.label) : crumb.label;
        return h("li", null, crumb.to && !last ? h("a", { href: crumb.to, "data-keep": `crumb ${crumb.to}` }, label) : h("span", { "aria-current": last ? "page" : undefined }, label));
      }),
    ),
  );
}
