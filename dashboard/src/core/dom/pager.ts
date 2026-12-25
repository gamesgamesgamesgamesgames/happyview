import { icon } from "@happyview/design-system/behaviors";
import { formatCount } from "../format";
import { h } from "./h";

/**
 * Cursor paging, keeping the cursors that led to each page so Previous
 * works on an API that only goes forward.
 */
export type Paging = { cursors: (string | undefined)[] };

export const firstPage = (): Paging => ({ cursors: [undefined] });
export const pageIndex = (paging: Paging) => paging.cursors.length - 1;
export const currentCursor = (paging: Paging) => paging.cursors[paging.cursors.length - 1];
export const nextPage = (paging: Paging, cursor: string): Paging => ({ cursors: [...paging.cursors, cursor] });
export const previousPage = (paging: Paging): Paging =>
  paging.cursors.length > 1 ? { cursors: paging.cursors.slice(0, -1) } : paging;

/** Previous and Next over a cursor-paged list, and where you are in it; nothing when there's one page. */
export function pager({
  label,
  index,
  pageSize,
  shown,
  total,
  hasNext,
  onPrevious,
  onNext,
  status,
}: {
  /** Where you are, when the range can't say it (a filtered page's count is only its own). */
  status?: string;
  label: string;
  index: number;
  pageSize: number;
  shown: number;
  total?: number;
  hasNext: boolean;
  onPrevious: () => void;
  onNext: () => void;
}): HTMLElement | null {
  if (index === 0 && !hasNext) return null;
  const start = index * pageSize + 1;
  return h(
    "nav",
    { class: "hv-pager", "aria-label": label },
    h(
      "button",
      { type: "button", class: "hv-button hv-button--secondary", disabled: index === 0, "data-keep": `${label}-previous`, onclick: onPrevious },
      h("span", { class: "hv-button-body" }, icon("chevron-left"), h("span", null, "Previous")),
    ),
    h("span", { class: "hv-pager-status" }, status ?? [`${formatCount(start)}–${formatCount(start + shown - 1)}`, total !== undefined && ` of ${formatCount(total)}`]),
    h(
      "button",
      { type: "button", class: "hv-button hv-button--secondary", disabled: !hasNext, "data-keep": `${label}-next`, onclick: onNext },
      h("span", { class: "hv-button-body" }, h("span", null, "Next"), icon("chevron-right")),
    ),
  );
}
