import { openDialog } from "@happyview/design-system/behaviors";
import { timestamp } from "../../dom/bits";
import { codeView } from "../../dom/code";
import { confirming } from "../../dom/confirm";
import { identity } from "../../dom/controls";
import { copyButton } from "../../dom/copy";
import { fact, h, redraw } from "../../dom/h";
import { host } from "../../dom/host";
import { resource, staleNotice, viewState } from "../../dom/resource";
import { corePaths } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { muted, recordLabels } from "./parts";

/**
 * One indexed record, in a sheet over its lexicon's records: where it came
 * from, and its JSON, with Delete. Closing it goes back to the records.
 */
export function recordSheet(root: HTMLElement, { api, basePath }: CoreInstance, { nsid, did, rkey }: { nsid: string; did: string; rkey: string }, signal: AbortSignal): void {
  const sheet = root.querySelector<HTMLDialogElement>("#record-sheet")!;
  const deleting = root.querySelector<HTMLDialogElement>("#record-delete")!;
  const $ = <E extends Element>(selector: string) => sheet.querySelector<E>(selector)!;
  const header = $<HTMLElement>(".hv-page-header");
  const body = $<HTMLElement>("[data-slot=body]");
  const back = `${basePath}${corePaths.lexicon(nsid, "records")}`;
  const uri = `at://${did}/${nsid}/${rkey}`;
  const record = resource(() => api.getRecord(uri), draw, signal);
  sheet.querySelector(".hv-dialog-title")!.textContent = `Record ${rkey}`;
  deleting.querySelector(".hv-dialog-title")!.textContent = `Delete ${rkey} from the index?`;

  $<HTMLButtonElement>("[data-action=delete-record]").addEventListener("click", (event) => openDialog(deleting, event.currentTarget as HTMLElement), { signal });
  confirming(
    deleting,
    async () => {
      await api.deleteRecord(uri);
      host().navigate(back);
    },
    {},
    signal,
  );

  function draw(): void {
    const loaded = record.get();
    const waiting = viewState(loaded, "this record", record.reload);
    header.hidden = body.hidden = waiting !== null;
    redraw($("[data-slot=state]"), waiting ?? staleNotice(loaded, record.reload));
    if (loaded.status !== "ready") return;
    const found = loaded.data;
    $("[data-slot=title]").textContent = found.rkey;
    $("[data-slot=uri]").textContent = found.uri;
    redraw($("[data-slot=copy]"), copyButton(root.querySelector<HTMLTemplateElement>("template[data-copy]")!, found.uri, "Copy AT URI"));
    redraw(
      $("[data-slot=facts]"),
      h(
        "dl",
        { class: "hv-facts" },
        fact("Owner", identity(api, found.handle ? `@${found.handle}` : undefined, found.did)),
        fact("Lexicon", h("a", { class: "hv-mono", href: back }, found.collection)),
        fact("Created", found.createdAt ? timestamp(found.createdAt) : muted("Not given")),
        fact("Indexed", found.indexedAt ? timestamp(found.indexedAt) : muted("not recorded")),
        fact("CID", [h("span", { class: "hv-mono hv-break" }, found.cid), copyButton(root.querySelector<HTMLTemplateElement>("template[data-copy]")!, found.cid, "Copy CID")], true),
        found.labels.length > 0 && fact("Labels", recordLabels(found, (did) => identity(api, undefined, did)), true),
      ),
    );
    redraw($("[data-slot=json]"), codeView(JSON.stringify(found.value, null, 2), "Record JSON"));
  }

  sheet.addEventListener("hv-dialog-close", () => host().returnTo(back), { once: true, signal });
  openDialog(sheet);
  // Opened as the page loads, the browser may not have focused into it yet.
  requestAnimationFrame(() => sheet.open && !sheet.contains(document.activeElement) && sheet.querySelector<HTMLElement>("[data-hv-close]")?.focus());
  draw();
}
