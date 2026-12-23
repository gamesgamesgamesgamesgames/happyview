import type { LexiconDetail } from "../../data/types";
import { stacked } from "../../dom/bits";
import { fact, frag, h } from "../../dom/h";
import { formatCount } from "../../format";
import { corePaths } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { authority, muted, publishCell } from "./parts";
import { typeLabel } from "./rules";

const sub = (text: string, tone?: "warning") => h("span", { class: tone ? "hv-sub hv-warning-text" : "hv-sub" }, text);

/** What "source" means: a project's lexicon and one added here are one kind; only where its file lives differs. */
function sourceText(lexicon: LexiconDetail): DocumentFragment {
  switch (lexicon.source) {
    case "network":
      return frag(h("span", null, "network"), sub("followed from its authority; not editable here"));
    case "project":
      return frag(h("span", null, "added here"), sub(lexicon.path ?? ""));
    case "manual":
      return frag(h("span", null, "added here"), sub("stored on this instance"));
  }
}

/**
 * Details (Figma 157:15941, 157:16921): a grid of labelled facts, the
 * description first and two columns wide, then records, handlers, and the
 * token cost in the same anatomy.
 */
export function detailsTab(lexicon: LexiconDetail, { api, basePath }: CoreInstance): HTMLElement {
  const { settings } = lexicon;
  return h(
    "dl",
    { class: "hv-facts" },
    h("div", { class: "hv-fact hv-fact--two" }, h("dt", null, "description"), h("dd", null, lexicon.description ?? muted("None"))),
    fact("namespace authority", authority(api, lexicon)),
    lexicon.source !== "network" && fact("last publish", publishCell(lexicon.publication)),
    lexicon.createdAt && fact("created at", stacked(lexicon.createdAt)),
    fact("type", typeLabel(lexicon.type).toLowerCase()),
    fact("source", sourceText(lexicon)),
    lexicon.updatedAt && fact("updated at", [stacked(lexicon.updatedAt), lexicon.revision ? sub(`revision ${lexicon.revision}`) : null]),
    lexicon.type === "record" &&
      fact("record count", [
        h("span", { class: "hv-num" }, lexicon.recordCount === undefined ? "not counted" : formatCount(lexicon.recordCount)),
        settings.indexed === false && sub("not indexing", "warning"),
      ]),
    lexicon.handlers.total > 0 &&
      fact("handlers", h("a", { href: `${basePath}${corePaths.lexicon(lexicon.nsid, "scripts")}` }, `${lexicon.handlers.set} of ${lexicon.handlers.total} set`)),
    (lexicon.type === "query" || lexicon.type === "procedure") &&
      fact(
        "token cost",
        settings.tokenCost == null
          ? [h("span", null, String(settings.defaultTokenCost)), sub("instance default")]
          : [h("span", null, String(settings.tokenCost)), settings.tokenCost === 0 && sub("free")],
      ),
  );
}
