import { openDialog } from "@happyview/design-system/behaviors";
import { scriptTarget, type ScriptTarget } from "../../data/handlers";
import { isLocked, type ScriptDetail } from "../../data/types";
import { badge, timestamp } from "../../dom/bits";
import { codeView } from "../../dom/code";
import { confirming } from "../../dom/confirm";
import { copyButton } from "../../dom/copy";
import { fact, h, redraw, stat } from "../../dom/h";
import { host } from "../../dom/host";
import { headerPart } from "../../dom/pageHeader";
import { resource, staleNotice, viewState } from "../../dom/resource";
import { formatBytes, formatCount, formatMs } from "../../format";
import { corePaths, resolveCoreRoute } from "../../routes";
import { onInstance, relativePath } from "../../shell/instanceFrame";
import { editorLanguage } from "../../ui/code/editor";
import { editedBadge, handles } from "../../ui/memberName";
import { mainRegion } from "../toolbar";
import { deleteEffect, scriptTitle } from "./rules";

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
    redraw(
      $("[data-slot=facts]"),
      h(
        "dl",
        { class: "hv-facts" },
        lexiconFact(target, basePath),
        fact("Language", [h("span", { class: "hv-mono" }, script.language), !script.runnable && badge("No interpreter installed", "danger")]),
        fact("Source", script.source === "project" ? h("span", { class: "hv-mono" }, script.path ?? "") : "Saved on this instance"),
        script.updatedAt && fact("Updated", timestamp(script.updatedAt)),
        script.description && fact("Description", script.description, true),
      ),
    );
    const stats = script.stats;
    $<HTMLElement>("[data-slot=stats]").hidden = !stats;
    redraw(
      $("[data-slot=figures]"),
      stats &&
        h(
          "dl",
          { class: "hv-stats" },
          stat("Runs", formatCount(stats.runs)),
          stat("Failures", formatCount(stats.failures)),
          stat("Avg runtime", stats.meanMs === null ? "—" : formatMs(stats.meanMs)),
          stat("Peak memory", stats.peakMemoryBytes === null ? "—" : formatBytes(stats.peakMemoryBytes)),
        ),
    );
    redraw($("[data-slot=source]"), codeView(script.body, "Script source", { language: editorLanguage(script.language) }));
  }
  draw();
});
