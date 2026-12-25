import { handlerSlots } from "../../data/handlers";
import type { LexiconDetail } from "../../data/types";
import { badge, stacked } from "../../dom/bits";
import { fact, h } from "../../dom/h";
import { formatBytes, formatCount, formatMs } from "../../format";
import { corePaths } from "../../routes";
import { backfillHint } from "../scripts/added";
import { muted } from "./parts";

/**
 * A lexicon's handlers (Figma 21:12546 record, 157:17166 query/procedure): a
 * card per slot. A set handler shows its description, file, last update,
 * and last day's runs, and links to its script; an unset one is muted and
 * links to the script form with its trigger and lexicon filled in.
 */
export function scriptsTab(lexicon: LexiconDetail, basePath: string, added = false): HTMLElement {
  const labels = new Map(handlerSlots(lexicon.type).map((slot) => [slot.trigger, slot.label]));
  const back = `?lexicon=${encodeURIComponent(lexicon.nsid)}`;
  const list = h(
    "ul",
    { class: "hv-rows", "aria-label": "Handlers" },
    lexicon.handlerSlots.map((slot) => {
      const script = slot.script;
      const stats = script?.stats;
      return h(
        "li",
        null,
        h(
          "article",
          { class: "hv-row", "data-muted": script ? undefined : "true" },
          h(
            "div",
            { class: "hv-row-main" },
            h(
              "div",
              { class: "hv-row-head" },
              h(
                "h3",
                { class: "hv-row-title" },
                h("a", { class: "hv-row-link", href: `${basePath}${script ? corePaths.script(slot.scriptId) : corePaths.newScript(slot.scriptId)}${script ? "" : back}` }, labels.get(slot.trigger)),
              ),
              script && !script.runnable && badge("no interpreter", "danger"),
            ),
            script
              ? h(
                  "dl",
                  { class: "hv-facts hv-facts--two" },
                  fact("description", script.description ?? muted("none"), true),
                  fact(script.path ? "project file" : "language", script.path ?? script.language),
                  script.updatedAt && fact("updated at", stacked(script.updatedAt)),
                  stats &&
                    fact("runs, last 24h", [
                      h("span", { class: "hv-num" }, formatCount(stats.runs)),
                      h(
                        "span",
                        { class: "hv-sub" },
                        stats.meanMs === null ? "no runs" : `${formatMs(stats.meanMs)} avg`,
                        stats.peakMemoryBytes !== null ? ` · ${formatBytes(stats.peakMemoryBytes)} peak` : "",
                        stats.failures > 0 ? ` · ${formatCount(stats.failures)} failed` : "",
                      ),
                    ]),
                )
              : h("p", { class: "hv-label" }, "unset"),
          ),
          h("span", { class: "hv-row-open", "aria-hidden": "true" }, script ? "→" : "+"),
        ),
      );
    }),
  );
  const hint = added ? backfillHint(lexicon.nsid, lexicon.recordCount, basePath) : null;
  return hint ? h("div", { class: "hv-stack" }, hint, list) : list;
}
