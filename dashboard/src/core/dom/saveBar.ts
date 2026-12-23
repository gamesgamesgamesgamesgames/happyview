import { saveBars, setKeep, setSaveState, type KeptPath } from "@happyview/design-system/behaviors";
import { button, h } from "./h";

export type SaveState = {
  dirty: boolean;
  saving: boolean;
  saved: boolean;
  error?: string;
  saveDisabled?: boolean;
  /** What the toast says once saved: "Saved" unless there's more to know. */
  savedText?: string;
  /** Nothing is saved yet: it shows with Save from the start; Discard and the review wait for a change. */
  isNew?: boolean;
  /** A form with a review step: "Review changes", which reads "Continue editing" while the review shows. */
  review?: { reviewing: boolean; disabled?: boolean };
  /** The region's name, when it changes with what's being saved. */
  label?: string;
};

type SaveBarOptions = {
  label: string;
  /** The page's UnsavedDialog, which the DS guard asks with. */
  dialog: HTMLDialogElement;
  /** Paths, base included, that keep the changes (the DS SaveBar's `keep`). */
  keep?: KeptPath[];
  /** The page carries its draft across a ClientRouter swap itself. */
  keepsDraft?: boolean;
  onDiscard: () => void;
  onSave: () => void;
  onReview?: () => void;
  quiet?: boolean;
};

/**
 * The DS SaveBar, drawn into `host` and fed by the page: it sticks to the
 * bottom of the screen while a form has changes, or its save failed. How a
 * save went is a toast; once saved, focus waits quietly where the bar was.
 * `host` must sit outside any form, or the bar would track that form itself.
 */
export function saveBar(
  host: HTMLElement,
  { label, dialog, keep = [], keepsDraft = false, onDiscard, onSave, onReview, quiet = false }: SaveBarOptions,
  signal: AbortSignal,
): (state: SaveState) => void {
  const status = h("p", { class: "hv-save-bar-status", "data-hv-save-status": true });
  const discard = button({ "data-hv-discard": true, hidden: true }, "Discard");
  const review = onReview && button({ hidden: true, onclick: () => onReview() }, "Review changes");
  const save = button({ variant: "primary", "data-hv-save": true }, "Save");
  const region = h("div", { class: "hv-save-bar", role: "region", "aria-label": label, hidden: true }, status, h("div", { class: "hv-save-bar-actions" }, discard, review, save));
  const bar = h(
    "div",
    { class: "hv-save-bar-slot", "data-hv-save-bar": true, "data-quiet": quiet, "data-hv-keep-draft": keepsDraft },
    h("p", { class: "hv-visually-hidden", role: "status", "aria-live": "polite", "data-hv-save-said": true }),
    region,
    h("p", { class: "hv-visually-hidden", tabindex: "-1", "data-hv-save-settled": true }),
    dialog,
  );
  setKeep(bar, keep);
  host.replaceChildren(bar);
  saveBars();
  bar.addEventListener("hv-discard", () => onDiscard(), { signal });
  bar.addEventListener("hv-save", () => onSave(), { signal });
  let wasSaving = false;
  let failed: string | null = null;

  return ({ dirty, saving, saved, error, saveDisabled = false, savedText = "Saved", isNew = false, review: reviewing, label: named }) => {
    region.setAttribute("aria-label", named ?? label);
    bar.dataset.savedText = savedText;
    bar.toggleAttribute("data-new", isNew);
    if (wasSaving && !saving && error) failed = error;
    if (!error) failed = null;
    wasSaving = saving;
    setSaveState(
      bar,
      saving
        ? { status: "saving" }
        : error && error === failed
          ? { status: "failed", error }
          : error
            ? { status: "dirty", problem: error }
            : dirty
              ? { status: "dirty" }
              : saved
                ? { status: "saved" }
                : { status: "clean" },
    );
    discard.hidden = !dirty;
    if (review) {
      review.hidden = !reviewing || !dirty;
      review.disabled = saving || Boolean(reviewing?.disabled);
      review.querySelector(".hv-button-body > span:last-child")!.textContent = reviewing?.reviewing ? "Continue editing" : "Review changes";
    }
    save.disabled = saveDisabled && !saving;
  };
}
