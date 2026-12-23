import { formatRelative, formatTimestamp, formatUtc } from "../format";

/** A link that opens in a new tab, and says so to a screen reader. */
export function newTab(href: string, label: string): HTMLAnchorElement {
  const link = document.createElement("a");
  link.href = href;
  link.target = "_blank";
  link.rel = "noreferrer";
  const note = document.createElement("span");
  note.className = "hv-visually-hidden";
  note.textContent = " (opens in a new tab)";
  link.append(label, note);
  return link;
}

/** `text` with a line-break chance after each dot, for long handles and domains. */
export function breakAtDots(text: string): (string | Node)[] {
  return text.split(".").flatMap((part, i, parts) => (i < parts.length - 1 ? [part, ".", document.createElement("wbr")] : [part]));
}

/** A badge, as the design system's Badge renders it. */
export function badge(text: string, tone: "neutral" | "accent" | "success" | "warning" | "danger" = "neutral"): HTMLSpanElement {
  const span = document.createElement("span");
  span.className = `hv-badge hv-badge--${tone}`;
  span.textContent = text;
  return span;
}

/** The template's first element, cloned. */
export function cloneFrom<E extends Element>(template: HTMLTemplateElement): E {
  return (template.content.cloneNode(true) as DocumentFragment).firstElementChild as E;
}

/** A labelled setting, as Overview's Row renders it. */
export function settingRow(label: string, value: (string | Node)[], sub?: (string | Node)[]): HTMLDivElement {
  const row = document.createElement("div");
  row.className = "hv-setting";
  const name = document.createElement("span");
  name.className = "hv-setting-label hv-mono";
  name.textContent = label;
  const values = document.createElement("span");
  values.className = "hv-setting-value";
  const main = document.createElement("span");
  main.append(...value);
  values.append(main);
  if (sub) {
    const note = document.createElement("span");
    note.className = "hv-sub";
    note.append(...sub);
    values.append(note);
  }
  row.append(name, values);
  return row;
}

/** A time, as core's Timestamp renders it: absolute, or relative with both in its title. */
export function timestamp(iso: string, relative = false): HTMLTimeElement {
  const time = document.createElement("time");
  time.className = "hv-time";
  time.dateTime = iso;
  const absolute = formatTimestamp(iso);
  time.title = relative ? `${absolute} · ${formatUtc(iso)}` : formatUtc(iso);
  time.textContent = relative ? formatRelative(iso) : absolute;
  return time;
}

/** Text in a monospace span. */
export function mono(text: string): HTMLSpanElement {
  const span = document.createElement("span");
  span.className = "hv-mono";
  span.textContent = text;
  return span;
}

/** A value as a model names it, for screens whose models stay free of the DOM so they can be tested. */
export type Cell = string | { mono: string } | { badge: string; tone?: Parameters<typeof badge>[1] } | { time: string; relative?: boolean };

export function cell(value: Cell): string | Node {
  if (typeof value === "string") return value;
  if ("mono" in value) return mono(value.mono);
  if ("badge" in value) return badge(value.badge, value.tone);
  return timestamp(value.time, value.relative);
}

/** An element with a class and children. */
export function el<K extends keyof HTMLElementTagNameMap>(tag: K, className?: string, ...children: (string | Node)[]): HTMLElementTagNameMap[K] {
  const element = document.createElement(tag);
  if (className) element.className = className;
  element.append(...children);
  return element;
}

/** A time as a fact shows it: the viewer's time, then UTC beneath it. */
export function stacked(iso: string): DocumentFragment {
  const time = document.createElement("time");
  time.className = "hv-time";
  time.dateTime = iso;
  time.textContent = formatTimestamp(iso);
  const utc = el("span", "hv-sub", formatUtc(iso));
  const fragment = document.createDocumentFragment();
  fragment.append(time, utc);
  return fragment;
}

/** The DS stacked table: in a narrow wrap each row becomes a card, each cell under its column's name. */
export function stackedTable(table: HTMLTableElement): HTMLTableElement {
  table.classList.add("hv-table--stack-container");
  const span = (cell: Element) => Number(cell.getAttribute("colspan") ?? 1);
  const names = [...table.querySelectorAll(":scope > thead > tr:first-child > th")].flatMap((th) => Array<string>(span(th)).fill(th.textContent?.trim() ?? ""));
  for (const row of table.querySelectorAll(":scope > tbody > tr")) {
    let at = 0;
    for (const td of row.children) {
      const name = names[at];
      if (td instanceof HTMLElement && name && !td.dataset.label && !td.classList.contains("hv-actions-cell")) td.dataset.label = name;
      at += span(td);
    }
  }
  return table;
}
