import { openDialog } from "@happyview/design-system/behaviors";
import { confirming } from "../../dom/confirm";
import { button, h, redraw, skeleton } from "../../dom/h";
import { choiceMenu } from "../../dom/menu";
import { failed, resource } from "../../dom/resource";
import type { CoreInstance } from "../../shell/instance";
import { toast } from "../../ui/toasts";

/**
 * Observability › Record Compression (POST /admin/storage/retrain): train a
 * collection a new zstd dictionary from its newest records. SQLite only,
 * one at a time.
 */
export function compressionPanel(panel: HTMLElement, { api }: CoreInstance, signal: AbortSignal): void {
  const slot = panel.querySelector<HTMLElement>("[data-slot=compression]")!;
  const dialog = panel.querySelector<HTMLDialogElement>("#compression-retrain")!;
  const status = resource(() => api.getDatabaseStatus(), () => draw(), signal);
  const lexicons = resource(() => api.listLexicons(), () => draw(), signal);
  let collection = "";
  let chosen = "";

  function draw(): void {
    const s = status.get();
    const l = lexicons.get();
    if (s.status === "loading" || l.status === "loading") return redraw(slot, skeleton("Loading collections…", 2));
    if (s.status === "error") return redraw(slot, failed("the database", s, status.reload));
    if (l.status === "error") return redraw(slot, failed("the collections", l, lexicons.reload));
    if (s.data.backend !== "sqlite") return redraw(slot, h("p", { class: "hv-notice", role: "note" }, `Record compression is for SQLite. This instance runs on ${s.data.backend}.`));
    const collections = l.data
      .filter((x) => x.type === "record" && (x.recordCount ?? 1) > 0)
      .map((x) => x.nsid)
      .sort();
    chosen = collections.includes(collection) ? collection : (collections[0] ?? "");
    const retrain = button(
      {
        disabled: !chosen,
        "data-keep": "retrain",
        onclick: () => {
          dialog.querySelector(".hv-dialog-title")!.textContent = `Retrain ${chosen}'s dictionary?`;
          openDialog(dialog, retrain);
        },
      },
      "Retrain dictionary",
    );
    redraw(
      slot,
      h(
        "section",
        { class: "hv-section", "aria-labelledby": "compression-heading" },
        h("h2", { id: "compression-heading", class: "hv-section-title" }, "retrain a dictionary"),
        h(
          "p",
          { class: "hv-sub" },
          "Records written from then on use the new dictionary, as do stored records the background task hasn't compressed yet. Records already compressed keep their dictionary.",
        ),
        h(
          "div",
          { class: "hv-form hv-form--row" },
          h(
            "div",
            { class: "hv-field" },
            h("label", { id: "compression-collection-label", for: "compression-collection-button", class: "hv-field-label" }, "Collection"),
            choiceMenu({
              id: "compression-collection",
              labelledby: "compression-collection-label",
              value: chosen,
              options: collections.map((nsid) => ({ value: nsid, label: nsid })),
              onSelect: (value) => {
                collection = value;
                chosen = value;
              },
            }),
          ),
        ),
        h("div", { class: "hv-section-actions" }, retrain),
      ),
    );
  }

  confirming(
    dialog,
    async () => {
      const name = chosen;
      const { dictId } = await api.retrainCompression(name);
      toast(`Dictionary ${dictId} is in use for ${name}.`);
    },
    {},
    signal,
  );
  draw();
}
