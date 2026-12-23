import { openDialog } from "@happyview/design-system/behaviors";
import type { AdminApi } from "../../data/api";
import { confirming } from "../../dom/confirm";
import { button, h, loading, redraw } from "../../dom/h";
import { corePaths } from "../../routes";
import { matchesText, purgeSubjectProblem, reachesLonger } from "./purge";

/**
 * Delete the event log entries about one account or record (POST
 * /admin/events/purge). The count comes first and any edit discards it; the
 * delete asks again, in `dialog`, and runs as a job.
 */
export function purgeSection(api: AdminApi, basePath: string, dialog: HTMLDialogElement, signal: AbortSignal): HTMLElement {
  let checked: { subject: string; count: number } | null = null;
  let checking = false;
  let error: string | null = null;
  let jobId: string | null = null;

  const input = h("input", {
    id: "purge-subject",
    class: "hv-input hv-input--setting",
    placeholder: "did:plc:…",
    autocomplete: "off",
    autocapitalize: "none",
    spellcheck: "false",
    "aria-describedby": "purge-subject-help",
  });
  const after = h("span", { class: "hv-slot" });
  const value = () => input.value.trim();
  const count = () => (checked?.subject === value() ? checked.count : null);

  const check = async () => {
    if (checking) return;
    const problem = purgeSubjectProblem(input.value);
    if (problem) {
      error = problem;
      return draw();
    }
    checking = true;
    error = null;
    draw();
    try {
      checked = { subject: value(), count: await api.countEvents({ subject: value() }) };
    } catch (cause) {
      error = cause instanceof Error ? cause.message : "Couldn't count the entries.";
    } finally {
      checking = false;
      draw();
    }
  };

  input.addEventListener(
    "input",
    () => {
      error = null;
      jobId = null;
      draw();
    },
    { signal },
  );
  input.addEventListener("keydown", (event) => event.key === "Enter" && void check(), { signal });

  function draw(): void {
    const n = count();
    if (error) input.setAttribute("aria-invalid", "true");
    else input.removeAttribute("aria-invalid");
    input.setAttribute("aria-describedby", error ? "purge-subject-error purge-subject-help" : "purge-subject-help");
    const checkButton = button({ "data-keep": "purge-check", onclick: () => void check() }, "Check matches");
    if (checking) loading(checkButton, true);
    const remove = button({ variant: "danger", disabled: !n, "data-keep": "purge-delete" }, "Delete entries");
    remove.addEventListener("click", () => {
      const shown = count();
      if (shown === null) return;
      dialog.querySelector(".hv-dialog-title")!.textContent = `Delete ${shown === 1 ? "1 entry" : `${shown.toLocaleString("en-US")} entries`}?`;
      redraw(dialog.querySelector("[data-slot=purge-body]")!, [
        h("p", null, "Every event log entry whose subject contains ", h("span", { class: "hv-mono hv-break" }, value()), " is deleted. This can't be undone."),
        reachesLonger(value()) && h("p", null, "Longer subjects that contain it go too."),
        h("p", null, "Protected entries, such as space access records, are kept."),
      ]);
      openDialog(dialog, remove);
    });
    redraw(after, [
      error && h("span", { id: "purge-subject-error", class: "hv-field-error" }, error),
      h("span", { class: "hv-inline" }, n !== null && h("span", { class: "hv-sub", role: "status" }, matchesText(n)), checkButton, remove),
      jobId &&
        h("span", { class: "hv-notice", role: "status" }, "Deleting in the background. ", h("a", { href: `${basePath}${corePaths.job(jobId)}` }, "View the job")),
    ]);
  }

  confirming(
    dialog,
    async () => {
      const started = await api.purgeEvents({ subject: value() });
      checked = null;
      jobId = started.jobId;
      draw();
    },
    // Delete entries is off again once the count is gone: focus goes on to the job.
    { after: () => after.querySelector("a") },
    signal,
  );
  draw();
  return h(
    "section",
    { class: "hv-section", "aria-labelledby": "purge-heading" },
    h("h2", { id: "purge-heading", class: "hv-section-title" }, "delete event log entries"),
    h(
      "div",
      { class: "hv-setting" },
      h(
        "div",
        { class: "hv-setting-text" },
        h("label", { for: "purge-subject", class: "hv-setting-label" }, "Subject"),
        h("p", { id: "purge-subject-help", class: "hv-sub" }, "A DID or AT URI. Every entry whose subject contains it matches."),
      ),
      h("span", { class: "hv-setting-value hv-stack" }, input, after),
    ),
  );
}
