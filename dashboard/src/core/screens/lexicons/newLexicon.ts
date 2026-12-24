import { parseJson } from "../../data/validate";
import { switchRow } from "../../dom/controls";
import { redraw } from "../../dom/h";
import { host } from "../../dom/host";
import { headerPart } from "../../dom/pageHeader";
import { saveBar } from "../../dom/saveBar";
import { corePaths } from "../../routes";
import { onInstance } from "../../shell/instanceFrame";
import { viewing } from "../../shell/viewer";
import { toast } from "../../ui/toasts";
import { jsonDraft, jsonPanel, type SaveLexicon } from "./lexiconEditor";
import { LEXICON_TEMPLATE } from "./rules";

/**
 * Add a lexicon by pasting or writing its document. Save shows from the
 * start, so the template can be saved as it is; saving opens the lexicon,
 * unless the instance had warnings, which are shown here first.
 */
onInstance("[data-screen=new-lexicon]", (root, instance, signal) => {
  const { api, basePath } = instance;
  const backfills = viewing(instance).holds("backfill:create");
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const actions = headerPart($("[data-slot=actions]"), "actions");
  const open = $<HTMLAnchorElement>("[data-slot=open]");
  actions.hidden = true;
  const draft = jsonDraft(LEXICON_TEMPLATE, { exact: true });
  let isNew = true;
  let indexed = true;
  let backfill = true;
  const isRecord = () => {
    const parsed = parseJson(draft.text());
    return parsed.ok && (parsed.value as { defs?: { main?: { type?: unknown } } } | null)?.defs?.main?.type === "record";
  };

  // Never replaces an existing lexicon: the upload is an upsert.
  const run: SaveLexicon = async (json) => {
    const record = isRecord();
    const result = await api.saveLexicon(json, { create: true, indexed: record ? indexed : undefined, backfill: record ? indexed && backfill : undefined });
    if (result.backfillJobId) toast(`Added ${result.nsid}. Its backfill has started.`);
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
  const options = $<HTMLElement>("[data-slot=options]");
  let shape = "";
  const drawOptions = () => {
    const record = isNew && isRecord();
    const next = JSON.stringify([record, indexed, backfill]);
    if (next === shape) return;
    shape = next;
    redraw(
      options,
      record && [
        switchRow({
          label: "Index records",
          checked: indexed,
          keep: "new-lexicon-index",
          onChange: (on) => {
            indexed = on;
            drawOptions();
          },
        }),
        indexed &&
          switchRow({
            label: "Backfill existing records",
            description: backfills ? "Fetches the records already on the network." : "A backfill needs the backfill:create permission.",
            checked: backfills && backfill,
            disabled: !backfills,
            keep: "new-lexicon-backfill",
            onChange: (on) => {
              backfill = on;
              drawOptions();
            },
          }),
      ],
    );
  };
  const bar = saveBar(
    panel.bar,
    {
      label: "Save the lexicon JSON",
      dialog: $<HTMLDialogElement>("#lexicon-new-unsaved"),
      quiet: true,
      onDiscard: () => draft.discard(),
      onSave: () => void draft.save(false, run),
      onReview: () => draft.setReviewing(!draft.reviewing()),
    },
    signal,
  );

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
  };
  draft.listen(sync, signal);
  draft.listen(drawOptions, signal);
  sync();
  drawOptions();
});
