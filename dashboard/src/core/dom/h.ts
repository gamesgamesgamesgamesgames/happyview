import { icon } from "@happyview/design-system/behaviors";

export type Child = string | number | Node | null | undefined | false | Child[];
type Value = string | number | boolean | null | undefined;
export type Attrs = { [name: string]: Value | Record<string, string> | ((event: Event) => void) | undefined } & {
  /** Properties set through the CSSOM, which a strict style-src allows. Kebab case, custom properties included. */
  style?: Record<string, string>;
};

const append = (parent: ParentNode, children: Child[]) => {
  for (const child of children) {
    if (child === null || child === undefined || child === false) continue;
    if (Array.isArray(child)) append(parent, child);
    else parent.append(typeof child === "number" ? String(child) : child);
  }
};

/**
 * An element, as JSX would make it: attributes by their HTML names (`class`,
 * `aria-label`), `true` for an empty attribute, nothing for false or
 * undefined, `on…` functions as listeners, and children flattened.
 */
export function h<K extends keyof HTMLElementTagNameMap>(tag: K, attrs?: Attrs | null, ...children: Child[]): HTMLElementTagNameMap[K] {
  const element = document.createElement(tag);
  for (const [name, value] of Object.entries(attrs ?? {})) {
    if (value === undefined || value === null || value === false) continue;
    if (name === "style") for (const [property, setting] of Object.entries(value as Record<string, string>)) element.style.setProperty(property, setting);
    else if (typeof value === "function") element.addEventListener(name.slice(2), value);
    else element.setAttribute(name, value === true ? "" : String(value));
  }
  append(element, children);
  return element;
}

export function frag(...children: Child[]): DocumentFragment {
  const fragment = document.createDocumentFragment();
  append(fragment, children);
  return fragment;
}

/** The design system's button (Button.astro), secondary unless a variant says otherwise. */
export function button({ variant = "secondary", size = "md", ...attrs }: Attrs & { variant?: "primary" | "secondary" | "ghost" | "danger"; size?: "sm" | "md" }, ...label: Child[]): HTMLButtonElement {
  const classes = ["hv-button", `hv-button--${variant}`, size === "sm" ? "hv-button--sm" : "", typeof attrs.class === "string" ? attrs.class : ""];
  return h("button", { type: "button", ...attrs, class: classes.filter(Boolean).join(" ") }, h("span", { class: "hv-button-body" }, h("span", null, label)));
}

/** `aria-disabled="true"`, or none: the attribute takes words, not presence. */
export function ariaDisabled(element: Element, off: boolean): void {
  if (off) element.setAttribute("aria-disabled", "true");
  else element.removeAttribute("aria-disabled");
}

/** A button's loading state, as core's Button shows it: busy, aria-disabled, and a spinner before its label. */
export function loading(press: HTMLButtonElement, on: boolean): void {
  press.toggleAttribute("data-loading", on);
  if (on) {
    press.setAttribute("aria-busy", "true");
    ariaDisabled(press, true);
    if (!press.querySelector(".hv-spinner")) press.querySelector(".hv-button-body")?.prepend(h("span", { class: "hv-spinner", "aria-hidden": "true" }));
  } else {
    press.removeAttribute("aria-busy");
    ariaDisabled(press, false);
    press.querySelector(".hv-spinner")?.remove();
  }
}

/** The design system's skeleton rows (State.astro), while something loads. */
export function skeleton(label: string, rows = 6): HTMLDivElement {
  return h(
    "div",
    { class: "hv-skeleton", role: "status" },
    h("span", { class: "hv-visually-hidden" }, label),
    Array.from({ length: rows }, () => h("div", { class: "hv-skeleton-row", "aria-hidden": "true" })),
  );
}

/** The design system's error state (State.astro): "Couldn't load …", the reason, and Try again. */
export function errorState(what: string, message: string, retry?: () => void): HTMLDivElement {
  return h(
    "div",
    { class: "hv-state hv-state--error", role: "alert" },
    icon("alert"),
    h("h2", { class: "hv-state-title" }, `Couldn't load ${what}`),
    h("div", { class: "hv-state-body" }, h("p", null, message)),
    retry && h("div", { class: "hv-state-action" }, button({ onclick: retry }, "Try again")),
  );
}

/** The design system's empty state (State.astro). */
export function emptyState(title: string, ...body: Child[]): HTMLDivElement {
  return h("div", { class: "hv-state hv-state--empty" }, h("h2", { class: "hv-state-title" }, title), body.length > 0 && h("div", { class: "hv-state-body" }, body));
}

const SVG = "http://www.w3.org/2000/svg";

/** An SVG element, attributes as written in SVG. */
export function svg<K extends keyof SVGElementTagNameMap>(tag: K, attrs?: Record<string, string | number | undefined> | null, ...children: Child[]): SVGElementTagNameMap[K] {
  const element = document.createElementNS(SVG, tag);
  for (const [name, value] of Object.entries(attrs ?? {})) if (value !== undefined) element.setAttribute(name, String(value));
  append(element, children);
  return element;
}

/**
 * Replaces what `slot` shows. Focus survives the redraw when the focused
 * element carries `data-keep`: its counterpart in the new content takes it.
 */
export function redraw(slot: Element, content: Child): void {
  const active = document.activeElement;
  const key = active instanceof HTMLElement && slot.contains(active) ? active.dataset.keep : undefined;
  slot.replaceChildren(frag(content));
  if (key) slot.querySelector<HTMLElement>(`[data-keep="${CSS.escape(key)}"]`)?.focus();
}

/**
 * As redraw, but only what reads differently is replaced, so a poll keeps a
 * selection or a hover in the rest: nothing when it all reads the same, and
 * just the changed children when one element keeps its shape.
 */
export function redrawChanged(slot: Element, content: Child): void {
  const next = document.createElement("div");
  next.append(frag(content));
  if (next.innerHTML === slot.innerHTML) return;
  const [was, now] = [slot.firstElementChild, next.firstElementChild];
  const same = (a: Element, b: Element) => a.cloneNode(false).isEqualNode(b.cloneNode(false));
  if (slot.childNodes.length === 1 && next.childNodes.length === 1 && was && now && same(was, now) && was.children.length === now.children.length) {
    const before = [...was.children];
    [...now.children].forEach((child, i) => before[i]!.outerHTML !== child.outerHTML && before[i]!.replaceWith(child));
    return;
  }
  redraw(slot, [...next.childNodes]);
}

/** A fact in an `hv-facts` list: its label, then its value. */
export const fact = (label: string, value: Child, wide = false) => h("div", { class: wide ? "hv-fact hv-fact--wide" : "hv-fact" }, h("dt", null, label), h("dd", null, value));

/** A figure in a stats list. */
export function stat(label: Child, value: Child, { note, title, delta }: { note?: Child; title?: string; delta?: Child } = {}): HTMLDivElement {
  return h(
    "div",
    { class: "hv-stat" },
    h("dt", null, label),
    h("dd", { title }, value, note && h("span", { class: "hv-stat-note" }, note), delta && h("span", { class: "hv-stat-delta" }, delta)),
  );
}
