import { openDialog } from "@happyview/design-system/behaviors";
import { scriptTarget, type ScriptTarget } from "../../data/handlers";
import { isLocked, type ScriptDetail } from "../../data/types";
import { badge, timestamp } from "../../dom/bits";
import { codeView } from "../../dom/code";
import { confirming } from "../../dom/confirm";
import { copyButton } from "../../dom/copy";
import { button, fact, h, redraw, stat } from "../../dom/h";
import { host } from "../../dom/host";
import { headerPart } from "../../dom/pageHeader";
import { resource, staleNotice, viewState } from "../../dom/resource";
import { formatBytes, formatCount, formatMs } from "../../format";
import { corePaths, resolveCoreRoute } from "../../routes";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { viewing } from "../../shell/viewer";
import { editorLanguage } from "../../ui/code/editor";
import { editedBadge, handles } from "../../ui/memberName";
import { mainRegion } from "../toolbar";
import { backfillHint, takeAddedScript } from "./added";
import { migrateDialog } from "./migrate";
import { deleteEffect, kindNote, scriptTitle } from "./rules";

const lexiconFact = (target: ScriptTarget, basePath: string) =>
  target.kind === "lexicon" && fact("Lexicon", h("a", { class: "hv-mono", href: `${basePath}${corePaths.lexicon(target.nsid, "scripts")}` }, target.nsid));

/**
 * One script: what it handles, how it's doing, and its source, with Edit
 * and Delete for a script saved on this instance. A project file's script
 * changes in its file, so it has neither.
 */
onInstance("[data-screen=script]", (root, instance, signal) => {
  const { api, basePath } = instance;
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const route = resolveCoreRoute(relativePath(instance));
  root.hidden = route.screen !== "script";
  if (route.screen !== "script") return;
  const { id } = route;
  const header = $<HTMLElement>(".hv-page-header");
  const body = $<HTMLElement>("[data-slot=body]");
  const state = $<HTMLElement>("[data-slot=state]");
  const synced = $<HTMLElement>("[data-slot=synced]");
  const meta = $<HTMLElement>("[data-slot=meta]");
  const actions = headerPart($("[data-slot=actions]"), "actions");
  const deleting = $<HTMLDialogElement>("#script-delete");
  const migrate = migrateDialog(root, api, signal);
  const added = takeAddedScript();
  const handle = handles(api);
  const detail = resource(() => api.getScript(id), draw, signal);
  $<HTMLAnchorElement>("[data-slot=edit]").href = `${basePath}${corePaths.editScript(id)}`;

  $<HTMLButtonElement>("[data-action=delete]").addEventListener("click", (event) => openDialog(deleting, event.currentTarget as HTMLElement), { signal });
  confirming(
    deleting,
    async () => {
      await api.deleteScript(id);
      // This page, and the button that opened the dialog, are gone.
      document.addEventListener("astro:page-load", () => mainRegion()?.focus({ preventScroll: true }), { once: true });
      host().navigate(`${basePath}${corePaths.scripts()}`);
    },
    {},
    signal,
  );

  function draw(): void {
    const loaded = detail.get();
    const waiting = viewState(loaded, "this script", detail.reload);
    header.hidden = body.hidden = waiting !== null;
    redraw(state, waiting ?? staleNotice(loaded, detail.reload));
    if (loaded.status !== "ready") {
      synced.hidden = true;
      return;
    }
    const script: ScriptDetail = loaded.data;
    const target = scriptTarget(script.id);
    $("[data-slot=title]").textContent = scriptTitle(script.id, target);
    $("[data-slot=id]").textContent = script.id;
    redraw($("[data-slot=copy]"), copyButton($<HTMLTemplateElement>("template[data-copy]"), script.id, "Copy script ID"));
    redraw(meta, editedBadge(script.editedSinceDeploy, handle, signal));
    actions.hidden = isLocked(script);
    synced.hidden = !(script.source === "project" && !isLocked(script) && script.editedSinceDeploy);
    $("[data-slot=effect]").textContent = deleteEffect(target);
    deleting.querySelector(".hv-dialog-title")!.textContent = `Delete ${script.id}?`;
    $<HTMLElement>("[data-slot=final]").hidden = script.recreatable !== false;
    deleting.querySelector("[data-confirm] .hv-button-body")!.textContent = script.recreatable === false ? "Delete anyway" : "Delete script";
    redraw($("[data-slot=notices]"), notices(script, target));
    $<HTMLElement>("[data-slot=source-section]").hidden = Boolean(script.module);
    redraw(
      $("[data-slot=facts]"),
      h(
        "dl",
        { class: "hv-facts" },
        lexiconFact(target, basePath),
        target.kind === "actor" && fact("Labels on", "Accounts"),
        script.module
          ? [
              fact("Module", h("span", { class: "hv-mono" }, script.module.module)),
              fact("Crate", h("span", { class: "hv-mono" }, script.module.path)),
              script.module.handler && fact("Handler", h("span", { class: "hv-mono" }, script.module.handler)),
              fact("Build", h("span", { class: "hv-mono hv-break" }, script.module.hash)),
            ]
          : [
              fact("Language", [h("span", { class: "hv-mono" }, script.language), !script.runnable && badge("No interpreter installed", "danger")]),
              fact("Source", script.source === "project" ? h("span", { class: "hv-mono" }, script.path ?? "") : "Saved on this instance"),
            ],
        script.updatedAt && fact("Updated", timestamp(script.updatedAt)),
        script.description && fact("Description", script.description, true),
      ),
    );
    const stats = script.stats;
    $<HTMLElement>("[data-slot=stats]").hidden = !stats;
    redraw($("[data-slot=figures]"), [
      stats &&
        h(
          "dl",
          { class: "hv-stats" },
          stat("Runs", formatCount(stats.runs)),
          stat("Failures", formatCount(stats.failures)),
          stat("Avg runtime", stats.meanMs === null ? "—" : formatMs(stats.meanMs)),
          stat("Peak memory", stats.peakMemoryBytes === null ? "—" : formatBytes(stats.peakMemoryBytes)),
        ),
      stats &&
        viewing(instance).holds("metrics:read") &&
        h("p", null, h("a", { href: `${instance.basePath}${corePaths.scriptsTab("performance")}?trigger=${encodeURIComponent(script.id)}` }, "More on its runs")),
    ]);
    redraw($("[data-slot=source]"), !script.module && codeView(script.body, "Script source", { language: editorLanguage(script.language) }));
  }

  function notices(script: ScriptDetail, target: ScriptTarget) {
    const pending = script.needsMigration ?? [];
    return [
      script.module && h("p", { class: "hv-notice", role: "note" }, "A compiled module answers this trigger. It changes when the module is rebuilt."),
      !script.module &&
        !script.runnable &&
        h(
          "p",
          { class: "hv-notice hv-notice--danger", role: "note" },
          `No interpreter is installed for ${script.language}, so this script doesn't run, and every trigger it's on fails until one is. Install one from `,
          h("a", { href: `${basePath}${corePaths.plugins()}` }, "Plugins"),
          ".",
        ),
      pending.length > 0 &&
        h(
          "div",
          { class: "hv-notice hv-stack", role: "note" },
          h("p", null, pending[0] === "unparseable" ? "This script doesn't parse as Lua, so whether it's on the v3 contract can't be read." : `This script still reads removed v2 globals: ${pending.join(", ")}.`),
          script.language === "lua" &&
            pending[0] !== "unparseable" &&
            h(
              "div",
              { class: "hv-section-actions" },
              button(
                {
                  "data-keep": "migrate",
                  onclick: (event) =>
                    migrate(id, { body: script.body, canApply: !isLocked(script) && viewing(instance).holds("scripts:manage"), applied: () => detail.reload() }, event.currentTarget as HTMLElement),
                },
                "Migrate",
              ),
            ),
        ),
      script.source === "project" && script.shadowsStored && h("p", { class: "hv-notice", role: "note" }, "A version saved on this instance is kept, and runs again if the file is removed."),
      kindNote(target) && h("p", { class: "hv-sub" }, kindNote(target)),
      added && target.kind === "lexicon" && added === target.nsid && backfillHint(added, undefined, basePath),
    ];
  }
  draw();
});
