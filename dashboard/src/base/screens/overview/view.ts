import type { Totals } from "../../../core/data/types";
import { stackedTable } from "../../../core/dom/bits";
import { h, stat } from "../../../core/dom/h";
import { formatCompact, formatCount } from "../../../core/format";

/** The old dashboard's home (GET /admin/stats): the totals, then every collection by its record count. */
export function overviewBody(totals: Totals): HTMLElement[] {
  const rows = [...(totals.byCollection ?? [])].sort((a, b) => b.count - a.count || a.collection.localeCompare(b.collection));
  return [
    h(
      "dl",
      { class: "hv-stats hv-stats--tiles" },
      stat("Records", formatCompact(totals.records), { title: formatCount(totals.records) }),
      stat("Collections", formatCount(totals.collections)),
    ),
    h(
      "section",
      { class: "hv-section", "aria-labelledby": "overview-collections" },
      h("h2", { id: "overview-collections", class: "hv-section-title" }, "collections"),
      rows.length === 0
        ? h("p", { class: "hv-sub" }, "No records yet.")
        : h(
            "div",
            { class: "hv-table-wrap" },
            stackedTable(
              h(
                "table",
                { class: "hv-table hv-table--keep-case" },
                h("thead", null, h("tr", null, h("th", { scope: "col" }, "collection"), h("th", { scope: "col", class: "hv-num" }, "records"))),
                h(
                  "tbody",
                  null,
                  rows.map((row) => h("tr", null, h("th", { scope: "row", class: "hv-mono" }, row.collection), h("td", { class: "hv-num" }, formatCount(row.count)))),
                ),
              ),
            ),
          ),
    ),
  ];
}
