import { openDialog } from "@happyview/design-system/behaviors";
import type { AdminApi } from "../../data/api";
import { diffLines, withContext } from "../../data/diff";
import type { CodemodResult } from "../../data/types";
import { diffView } from "../../dom/code";
import { confirming } from "../../dom/confirm";
import { errorWords } from "../../dom/errors";
import { h, redraw, skeleton } from "../../dom/h";
import { toast } from "../../ui/toasts";

/**
 * What the codemod rewrites a script to. Stored: Apply stores it, past any
 * markers only once they're accepted. A draft (an editor's unsaved text):
 * Use the rewrite puts it in the editor, and nothing is saved.
 */
export type MigrateTarget = { body: string; draft: (source: string) => void } | { body: string; canApply: boolean; applied: () => void };

export function migrateDialog(root: HTMLElement, api: AdminApi, signal: AbortSignal): (id: string, target: MigrateTarget, opener?: HTMLElement) => void {
  const dialog = root.querySelector<HTMLDialogElement>("#script-migrate")!;
  const about = dialog.querySelector<HTMLElement>("[data-slot=about]")!;
  const slot = dialog.querySelector<HTMLElement>("[data-slot=result]")!;
  const confirm = dialog.querySelector<HTMLButtonElement>("[data-confirm]")!;
  let target: MigrateTarget | null = null;
  let id = "";
  let result: CodemodResult | null = null;
  let withMarkers = false;
  let run: AbortController | null = null;

  const ready = () => {
    if (!target || !result?.changed) return false;
    return "draft" in target || result.notes.length === 0 || withMarkers;
  };

  const draw = (state: "loading" | "ready" | { failed: unknown }) => {
    if (state === "loading" || !target) return redraw(slot, skeleton("Rewriting…", 4));
    if (state !== "ready") return redraw(slot, h("p", { class: "hv-field-error", role: "alert" }, errorWords(state.failed)));
    const shown = result!;
    const draft = "draft" in target;
    const notes = shown.notes.length;
    redraw(slot, [
      shown.changed
        ? diffView(withContext(diffLines(target.body, shown.source)), "Rewrite")
        : notes === 0 && h("p", null, "This script is already on the v3 contract. There's nothing to rewrite."),
      notes > 0 &&
        h(
          "div",
          { class: "hv-stack hv-migrate-notes" },
          h("p", null, `${notes} ${notes === 1 ? "construct is" : "constructs are"} left for you to finish, marked `, h("code", null, "-- codemod:"), " in the rewrite. The line numbers are the original script's."),
          h(
            "ul",
            { class: "hv-plain-list" },
            shown.notes.map((note) => h("li", null, h("span", { class: "hv-mono" }, `line ${note.line}`), ` ${note.message}`)),
          ),
          draft && h("p", { class: "hv-sub" }, "A marked line still reads a removed global, so saving refuses the script until each one is rewritten by hand."),
          shown.changed &&
            !draft &&
            h(
              "label",
              { class: "hv-check" },
              h("input", {
                type: "checkbox",
                checked: withMarkers,
                onchange: (event: Event) => {
                  withMarkers = (event.currentTarget as HTMLInputElement).checked;
                  dialog.dispatchEvent(new Event("input"));
                },
              }),
              `Apply with ${notes} ${notes === 1 ? "marker" : "markers"} left`,
            ),
        ),
    ]);
  };

  confirming(
    dialog,
    async () => {
      if (!target || !result?.changed) return;
      if ("draft" in target) return target.draft(result.source);
      await api.migrateScript(id, { apply: true, allowMarkers: withMarkers });
      toast("Script migrated.");
      target.applied();
    },
    { ready },
    signal,
  );
  dialog.addEventListener("hv-dialog-close", () => run?.abort(), { signal });

  return (script, next, opener) => {
    id = script;
    target = next;
    result = null;
    withMarkers = false;
    const draft = "draft" in next;
    about.replaceChildren(
      "Rewrites removed globals onto ",
      h("code", null, 'require("internal.*")'),
      " and ",
      h("code", null, 'require("happyview.*")'),
      draft ? ". Using it replaces the editor's text, and nothing is saved until you save the script." : ". Nothing is saved until you apply it.",
    );
    confirm.querySelector(".hv-button-body")!.textContent = draft ? "Use the rewrite" : "Apply";
    confirm.hidden = !draft && !next.canApply;
    run?.abort();
    const mine = (run = new AbortController());
    draw("loading");
    openDialog(dialog, opener);
    api.migrateScript(id, draft ? { source: next.body } : {}).then(
      (answer) => {
        if (mine.signal.aborted) return;
        result = answer;
        draw("ready");
        dialog.dispatchEvent(new Event("input"));
      },
      (cause: unknown) => !mine.signal.aborted && draw({ failed: cause }),
    );
  };
}
