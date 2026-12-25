/** The DS PageHeader box an element slotted into it sits in, to show or hide along with what it holds. */
export const headerPart = (slotted: Element, part: "subtitle" | "actions"): HTMLElement => slotted.closest<HTMLElement>(`.hv-page-header-${part}`)!;

/** Sets a PageHeader's title, keeping its icon. */
export function setPageTitle(title: Element, ...text: (string | Node)[]): void {
  title.replaceChildren(...[...title.children].filter((child) => child.matches(".hv-icon")), ...text);
}
