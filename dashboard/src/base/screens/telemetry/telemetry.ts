import type { TelemetryChange, TelemetryDetail, TelemetrySettings } from "../../../core/data/types";
import { codeView } from "../../../core/dom/code";
import { switchRow } from "../../../core/dom/controls";
import { button, h, loading, redraw, skeleton } from "../../../core/dom/h";
import { failed, resource } from "../../../core/dom/resource";
import { onInstance } from "../../../core/shell/instanceFrame";
import { toast } from "../../../core/ui/toasts";
import { modeChoices } from "./choices";

const DETAILS: { key: TelemetryDetail; label: string; hint: string }[] = [
  { key: "lexiconNames", label: "Lexicon names", hint: "The NSIDs of the lexicons and collections on this instance. A custom NSID often names your app." },
  {
    key: "lexiconStructure",
    label: "Lexicon structure",
    hint: "Counts only: which definition types appear, nesting depth, field counts, and which primitives are used. No field names and no descriptions.",
  },
  {
    key: "lexiconDocuments",
    label: "Full lexicon documents",
    hint: "The complete schema JSON. This is the largest ask on this page. For an unreleased product, your schema may be the most sensitive thing you have.",
  },
];

export const telemetryLead = (managed: boolean) =>
  managed
    ? "This instance's hosting platform requires a daily report, so these settings can't be changed here. The report covers the instance only: no contact details and no lexicon names or documents."
    : "Off by default. Everything below is opt-in, each part separately, and you can read the exact report before you turn anything on.";

onInstance("[data-screen=telemetry]", (root, { api }, signal) => {
  const $ = <E extends Element>(selector: string) => root.querySelector<E>(selector)!;
  const stateSlot = $<HTMLElement>("[data-slot=state]");
  const body = $<HTMLElement>("[data-slot=body]");
  const contact = $<HTMLInputElement>("#telemetry-contact-input");
  let busy: keyof TelemetryChange | null = null;
  let cohort: number | null | undefined;
  let seeded = false;

  // The latest answer: the first read's, then each change's.
  let latest: TelemetrySettings | null = null;
  const settings = resource(
    () => api.telemetry.get(),
    () => {
      const read = settings.get();
      if (read.status === "ready") latest = read.data;
      draw();
    },
    signal,
  );
  const preview = resource(() => api.telemetry.preview(), () => drawPreview(), signal);

  const patch = (field: keyof TelemetryChange, change: TelemetryChange) => {
    if (busy) return draw();
    busy = field;
    draw();
    api.telemetry
      .update(change)
      .then(
        (next) => {
          if (signal.aborted) return;
          latest = next;
          // The report changes with the settings, so it's read again beside them.
          preview.reload();
        },
        () => !signal.aborted && toast("Couldn't update the telemetry settings.", "error"),
      )
      .finally(() => {
        busy = null;
        if (signal.aborted) return;
        draw();
        if (contactWaiting) commitContact();
      });
  };

  const current = () => latest;

  // A contact changed while another change saves goes once that one is done.
  let contactWaiting = false;
  function commitContact() {
    contactWaiting = busy !== null;
    const now = current();
    const value = contact.value.trim();
    if (contactWaiting || !now || value === (now.contact ?? "")) return;
    patch("contact", { contact: value });
  }
  contact.addEventListener("change", commitContact, { signal });
  contact.addEventListener("keydown", (event) => event.key === "Enter" && contact.blur(), { signal });

  const send = button({ variant: "primary", "data-keep": "send" }, "Send and compare");
  send.addEventListener(
    "click",
    () => {
      if (send.getAttribute("aria-busy") === "true") return;
      loading(send, true);
      api.telemetry.send().then(
        (sent) => {
          if (signal.aborted) return;
          cohort = sent.cohortSize;
          toast(sent.cohortSize === null ? "Sent. Not enough comparable instances yet for a comparison." : "Sent. Comparison updated below.");
          loading(send, false);
          draw();
        },
        // The collector's own error can name its host or its internals: only that nothing went.
        () => {
          if (signal.aborted) return;
          toast("Couldn't reach the telemetry collector. Nothing was sent.", "error");
          loading(send, false);
        },
      );
    },
    { signal },
  );

  function drawPreview() {
    const read = preview.get();
    redraw(
      $<HTMLElement>("[data-slot=preview]"),
      read.status === "loading" ? skeleton("Loading the report…", 6) : read.status === "error" ? failed("the report", read, preview.reload) : codeView(JSON.stringify(read.data, null, 2), "The report"),
    );
  }

  function draw() {
    const read = settings.get();
    body.hidden = !latest;
    redraw(stateSlot, read.status === "loading" ? skeleton("Loading the telemetry settings…", 6) : read.status === "error" ? failed("the telemetry settings", read, settings.reload) : null);
    if (!latest) return;
    const now = latest;
    const sharing = now.mode !== "off";
    if (!seeded) {
      contact.value = now.contact ?? "";
      seeded = true;
    }
    $<HTMLElement>("[data-slot=lead]").textContent = telemetryLead(now.managed);
    redraw($<HTMLElement>("[data-slot=modes]"), modeChoices("telemetry-mode", now.mode, now.managed, (mode) => patch("mode", { mode })));
    for (const part of root.querySelectorAll<HTMLElement>("[data-unmanaged]")) part.hidden = now.managed;
    contact.disabled = !sharing;
    redraw(
      $<HTMLElement>("[data-slot=details]"),
      DETAILS.map((d) =>
        switchRow({
          label: d.label,
          description: d.hint,
          checked: now[d.key],
          loading: busy === d.key,
          disabled: !sharing || (busy !== null && busy !== d.key),
          keep: d.key,
          onChange: (on) => patch(d.key, { [d.key]: on }),
        }),
      ),
    );
    redraw($<HTMLElement>("[data-slot=collector]"), h("p", { class: "hv-sub" }, "Sent to ", h("span", { class: "hv-mono hv-break" }, now.collectorUrl)));
    redraw(
      $<HTMLElement>("[data-slot=send]"),
      now.mode === "manual" && [
        h("div", { class: "hv-section-actions" }, send),
        h("p", { class: "hv-sub" }, "Counters are lifetime totals, so sending once in a while still gives an accurate picture. You lose resolution, not accuracy."),
      ],
    );
    if (cohort) $<HTMLElement>("[data-slot=send]").append(h("p", { role: "status" }, `Compared against ${cohort} instances of a similar size.`));
  }

  draw();
  drawPreview();
});
