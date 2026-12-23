import { openDialog } from "@happyview/design-system/behaviors";
import type { AdminApi } from "../../data/api";
import { confirming } from "../../dom/confirm";
import { button, h, loading, redraw } from "../../dom/h";
import { corePaths } from "../../routes";
import { CATEGORIES, SEVERITIES } from "../logs/eventQuery";
import { matchesText, NO_PURGE_FORM, purgeFilter, purgeScope, purgeSubjectProblem, reachesLonger, purgeProblem, type PurgeForm } from "./purge";

/**
 * Delete the event log entries matching every filter set, or every entry
 * (POST /admin/events/purge). The count comes first and any edit discards
 * it; the delete asks again, in `dialog`, and runs as a job.
 */
export function purgeSection(api: AdminApi, basePath: string, dialog: HTMLDialogElement, signal: AbortSignal): HTMLElement {
  let form: PurgeForm = NO_PURGE_FORM;
  let checked: { key: string; count: number } | null = null;
  let checking = false;
  let error: string | null = null;
  let jobId: string | null = null;

  const text = (id: string, placeholder: string) =>
    h("input", { id, class: "hv-input hv-input--setting", placeholder, autocomplete: "off", autocapitalize: "none", spellcheck: "false", "aria-describedby": `${id}-help` });
  const subject = text("purge-subject", "did:plc:…");
  const type = text("purge-type", "record.skipped");
  const from = h("input", { id: "purge-from", class: "hv-input", type: "date" });
  const to = h("input", { id: "purge-to", class: "hv-input", type: "date" });
  const checks = (name: "severity" | "category", values: readonly string[]) =>
    h(
      "div",
      { class: "hv-check-row" },
      values.map((value) => h("label", { class: "hv-check" }, h("input", { type: "checkbox", name: `purge-${name}`, value }), value)),
    );
  const severities = checks("severity", SEVERITIES);
  const categories = checks("category", CATEGORIES);
  const ticked = (row: HTMLElement) => [...row.querySelectorAll<HTMLInputElement>("input:checked")].map((box) => box.value);
  const read = (): PurgeForm => ({ subject: subject.value, type: type.value, severity: ticked(severities), category: ticked(categories), from: from.value, to: to.value });

  const after = h("span", { class: "hv-slot" });
  const key = () => JSON.stringify(purgeFilter(form));
  const count = () => (checked?.key === key() ? checked.count : null);

  const check = async () => {
    if (checking) return;
    form = read();
    const problem = purgeProblem(form);
    if (problem) {
      error = problem;
      return draw();
    }
    checking = true;
    error = null;
    draw();
    const asked = key();
    try {
      checked = { key: asked, count: await api.countEvents(purgeFilter(form)) };
    } catch (cause) {
      error = cause instanceof Error ? cause.message : "Couldn't count the entries.";
    } finally {
      checking = false;
      draw();
    }
  };

  const edited = () => {
    form = read();
    error = null;
    jobId = null;
    draw();
  };

  function draw(): void {
    const n = count();
    const subjectWrong = error !== null && purgeSubjectProblem(form.subject) === error;
    if (subjectWrong) subject.setAttribute("aria-invalid", "true");
    else subject.removeAttribute("aria-invalid");
    subject.setAttribute("aria-describedby", subjectWrong ? "purge-subject-error purge-subject-help" : "purge-subject-help");
    const checkButton = button({ "data-keep": "purge-check", onclick: () => void check() }, "Check matches");
    if (checking) loading(checkButton, true);
    const remove = button({ variant: "danger", disabled: !n, "data-keep": "purge-delete" }, "Delete entries");
    remove.addEventListener("click", () => {
      const shown = count();
      if (shown === null) return;
      const scope = purgeScope(form);
      const value = form.subject.trim();
      dialog.querySelector(".hv-dialog-title")!.textContent = `Delete ${shown === 1 ? "1 entry" : `${shown.toLocaleString("en-US")} entries`}?`;
      redraw(dialog.querySelector("[data-slot=purge-body]")!, [
        h("p", null, scope.length > 0 ? "Every event log entry matching all of these is deleted. This can't be undone." : "Every event log entry is deleted. This can't be undone."),
        scope.length > 0 && h("ul", { class: "hv-value-list" }, scope.map((line) => h("li", { class: "hv-break" }, line))),
        value && reachesLonger(value) && h("p", null, "Longer subjects that contain it go too."),
        h("p", null, "Protected entries, such as space access records, are kept."),
      ]);
      openDialog(dialog, remove);
    });
    redraw(after, [
      error && h("span", { id: subjectWrong ? "purge-subject-error" : "purge-error", class: "hv-field-error" }, error),
      h("span", { class: "hv-inline" }, n !== null && h("span", { class: "hv-sub", role: "status" }, matchesText(n)), checkButton, remove),
      jobId &&
        h("span", { class: "hv-notice", role: "status" }, "Deleting in the background. ", h("a", { href: `${basePath}${corePaths.job(jobId)}` }, "View the job")),
    ]);
  }

  confirming(
    dialog,
    async () => {
      const started = await api.purgeEvents(purgeFilter(form));
      checked = null;
      jobId = started.jobId;
      draw();
    },
    // Delete entries is off again once the count is gone: focus goes on to the job.
    { after: () => after.querySelector("a") },
    signal,
  );

  const row = (label: Node | string, help: string, control: Node, id?: string) =>
    h(
      "div",
      { class: "hv-setting" },
      h(
        "div",
        { class: "hv-setting-text" },
        id ? h("label", { for: id, class: "hv-setting-label" }, label) : h("span", { class: "hv-setting-label" }, label),
        h("p", { id: id && `${id}-help`, class: "hv-sub" }, help),
      ),
      h("span", { class: "hv-setting-value" }, control),
    );
  const fields = h(
    "div",
    { class: "hv-stack" },
    row("Subject", "A DID or AT URI. Every entry whose subject contains it matches.", subject, "purge-subject"),
    row("Type", "One event type, such as record.skipped.", type, "purge-type"),
    row("Severity", "Any of those ticked.", severities),
    row("Category", "Any of those ticked.", categories),
    row(
      "Dates",
      "Whole days, both included.",
      h(
        "span",
        { class: "hv-range-row" },
        h("span", { class: "hv-field hv-range-end" }, h("label", { for: "purge-from", class: "hv-field-label" }, "From"), from),
        h("span", { class: "hv-field hv-range-end" }, h("label", { for: "purge-to", class: "hv-field-label" }, "To"), to),
      ),
    ),
  );
  fields.addEventListener("input", edited, { signal });
  for (const field of [subject, type]) field.addEventListener("keydown", (event) => event.key === "Enter" && void check(), { signal });

  draw();
  return h(
    "section",
    { class: "hv-section", "aria-labelledby": "purge-heading" },
    h("h2", { id: "purge-heading", class: "hv-section-title" }, "delete event log entries"),
    h("p", { class: "hv-sub" }, "Entries matching every filter you set are deleted. With none set, all of them are."),
    fields,
    h("div", { class: "hv-stack" }, after),
  );
}
