import type { AdminApi } from "../../data/api";
import { handlerSlots, scriptId } from "../../data/handlers";
import type { IndexedRecord, LexiconSummary, LexiconType, Publication, ScriptSummary } from "../../data/types";
import { badge, stacked } from "../../dom/bits";
import { identity } from "../../dom/controls";
import { fact, frag, h, type Child } from "../../dom/h";
import { formatCount } from "../../format";
import { corePaths } from "../../routes";
import { editedBadge } from "../../ui/memberName";
import { typeLabel } from "./rules";

export const muted = (text: string) => h("span", { class: "hv-muted" }, text);

/** Figma's type badge: a black pill, the type in lower case. */
export const typeBadge = (type: LexiconType) => badge(typeLabel(type).toLowerCase());

/** A dash for an empty cell, with words for a screen reader. */
export const notApplicable = (label: string) => h("span", { class: "hv-muted" }, h("span", { "aria-hidden": "true" }, "—"), h("span", { class: "hv-visually-hidden" }, label));

/** Where publishing stands, in a word or a time: the viewer's time with UTC beneath. */
export function publishCell(publication: Publication | undefined): Node {
  if (!publication) return muted("Not published");
  switch (publication.status) {
    case "current":
      return publication.publishedAt ? stacked(publication.publishedAt) : h("span", null, "Published");
    case "outdated":
      return frag(publication.publishedAt && stacked(publication.publishedAt), h("span", { class: "hv-sub hv-warning-text" }, "this lexicon has unpublished changes"));
    case "unpublished":
      return muted("Not published");
    case "withdrawn":
      return muted("Withdrawn");
    case "no_rule":
      return muted("No rule");
    case "target_unavailable":
      return badge("Destination unavailable", "danger");
    case "moved":
      return badge("Moved", "warning");
  }
}

/** A lexicon's authority: its handle or domain over its DID. */
export const authority = (api: AdminApi, lexicon: LexiconSummary) => identity(api, lexicon.authority.handle ?? lexicon.authority.domain, lexicon.authority.did);

type RowContext = { api: AdminApi; basePath: string; handle: (did: string) => Promise<string | undefined>; signal: AbortSignal };

const head = (lexicon: LexiconSummary, { basePath, handle, signal }: RowContext) =>
  h(
    "div",
    { class: "hv-row-head" },
    h("h2", { class: "hv-row-title" }, h("a", { class: "hv-row-link hv-mono", href: `${basePath}${corePaths.lexicon(lexicon.nsid)}` }, lexicon.nsid)),
    h("span", { class: "hv-inline" }, editedBadge(lexicon.editedSinceDeploy, handle, signal), typeBadge(lexicon.type)),
  );

const open = () => h("span", { class: "hv-row-open", "aria-hidden": "true" }, "→");

/** A lexicon in the compact list (Figma 19:8856): its NSID, which covers the row, and its type. */
export const lexiconRow = (lexicon: LexiconSummary, context: RowContext) =>
  h("article", { class: "hv-row" }, h("div", { class: "hv-row-main" }, head(lexicon, context)), open());

/** A lexicon as a card (Figma 5:3458): its facts on the left, its handlers on the right, each set one a link. */
export function lexiconCard(lexicon: LexiconSummary, scripts: ScriptSummary[] | undefined, context: RowContext): HTMLElement {
  const slots = handlerSlots(lexicon.type);
  const { api, basePath } = context;
  return h(
    "article",
    { class: "hv-row" },
    h(
      "div",
      { class: "hv-row-main" },
      head(lexicon, context),
      h(
        "div",
        { class: "hv-row-body" },
        h(
          "dl",
          { class: "hv-facts hv-facts--stack" },
          fact("namespace authority", authority(api, lexicon)),
          lexicon.source !== "network" && lexicon.source !== "plugin" && fact("last publish", publishCell(lexicon.publication)),
          lexicon.type === "record" &&
            fact("record count", lexicon.recordCount === undefined ? notApplicable("Not counted") : h("span", { class: "hv-num" }, formatCount(lexicon.recordCount))),
        ),
        slots.length > 0 &&
          h(
            "dl",
            { class: "hv-facts hv-facts--stack" },
            fact(
              "scripts",
              h(
                "ul",
                { class: "hv-handlers hv-layered" },
                slots.map((slot) => {
                  const id = scriptId(slot.trigger, lexicon.nsid);
                  const set = scripts?.some((s) => s.id === id);
                  return h(
                    "li",
                    null,
                    set
                      ? h("a", { class: "hv-handler", href: `${basePath}${corePaths.script(id)}` }, h("span", null, slot.label), h("span", { "aria-hidden": "true" }, "→"))
                      : h("span", { class: "hv-handler" }, h("span", null, slot.label), h("span", { class: "hv-visually-hidden" }, scripts ? ": not set" : "")),
                  );
                }),
              ),
            ),
          ),
      ),
    ),
    open(),
  );
}

/** A record's labels: its owner's own in a quiet badge, a labeler's as a warning, each saying who applied it. */
export function recordLabels(record: Pick<IndexedRecord, "did" | "labels">, name?: (did: string) => Child): HTMLElement {
  return h(
    "span",
    { class: "hv-inline" },
    record.labels.map((label) => {
      const self = label.source === record.did;
      const tag = badge(label.value, self ? "neutral" : "warning");
      tag.title = self ? "Applied by the record's owner" : label.source ? `Applied by ${label.source}` : "Applied by a labeler";
      return name && label.source && !self ? h("span", { class: "hv-inline" }, tag, h("span", { class: "hv-sub" }, "from ", name(label.source))) : tag;
    }),
  );
}
