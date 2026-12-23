import { host } from "../../dom/host";
import { saveBar } from "../../dom/saveBar";
import { unsavedGuard } from "../../dom/unsaved";
import { corePaths } from "../../routes";
import { onInstance } from "../../shell/instanceFrame";
import { jsonDraft, jsonPanel, type SaveLexicon } from "./lexiconEditor";
import { LEXICON_TEMPLATE } from "./rules";

/**
 * Add a lexicon by pasting or writing its document. Save shows from the
 * start, so the template can be saved as it is; saving opens the lexicon,
 * unless the instance had warnings, which are shown here first.
 */
onInstance("[data-screen=new-lexicon]", (root, { api, basePath }, signal) => {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const actions = $<HTMLElement>("[data-slot=actions]");
  const open = $<HTMLAnchorElement>("[data-slot=open]");
  actions.hidden = true;
  const draft = jsonDraft(LEXICON_TEMPLATE, { exact: true });
  let isNew = true;

  // Never replaces an existing lexicon: the upload is an upsert.
  const run: SaveLexicon = async (json) => {
    const result = await api.saveLexicon(json, { create: true });
    if (result.issues.length === 0) host().navigate(`${basePath}${corePaths.lexicon(result.nsid)}`, { force: true });
    else {
      isNew = false;
      open.href = `${basePath}${corePaths.lexicon(result.nsid)}`;
      open.textContent = `Open ${result.nsid}`;
      actions.hidden = false;
      draft.reset(JSON.stringify(json, null, 2));
    }
    return { issues: result.issues };
  };

  const panel = jsonPanel($("[data-slot=editor]"), draft, { cancel: () => host().navigate(`${basePath}${corePaths.lexicons()}`, { force: true }), focus: true }, signal);
  const bar = saveBar(
    panel.bar,
    {
      label: "Save the lexicon JSON",
      quiet: true,
      onDiscard: () => draft.discard(),
      onSave: () => void draft.save(false, run),
      onReview: () => draft.setReviewing(!draft.reviewing()),
    },
    signal,
  );
  const guard = unsavedGuard($<HTMLDialogElement>("#lexicon-new-unsaved"), () => draft.discard(), signal);

  const sync = () => {
    const dirty = draft.dirty();
    const errors = draft.issues().filter((issue) => issue.severity === "error").length;
    bar({
      dirty,
      isNew,
      saving: draft.saving() !== null,
      saved: false,
      error: (dirty || isNew) && errors > 0 ? `${errors} ${errors === 1 ? "problem" : "problems"} to fix` : undefined,
      saveDisabled: errors > 0,
      review: { reviewing: draft.reviewing(), disabled: errors > 0 },
    });
    guard(dirty);
  };
  draft.listen(sync, signal);
  sync();
});
