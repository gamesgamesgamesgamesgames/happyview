import { openDialog } from "@happyview/design-system/behaviors";
import type { JobSchedule } from "../../data/types";
import { badge, stacked, stackedTable } from "../../dom/bits";
import { codeView } from "../../dom/code";
import { confirming } from "../../dom/confirm";
import { button, emptyState, fact, h, loading, redraw, skeleton } from "../../dom/h";
import { host } from "../../dom/host";
import { headerPart } from "../../dom/pageHeader";
import { failed, resource, staleNotice, viewState } from "../../dom/resource";
import { formatDuration } from "../../format";
import { corePaths } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { listMemory } from "../../shell/listMemory";
import { memberNames } from "../../ui/memberName";
import { toast } from "../../ui/toasts";
import { cadence, SCHEDULE_SOURCES } from "./backfillRules";

const muted = (text: string) => h("span", { class: "hv-muted" }, text);
const enabledBadge = (s: JobSchedule) => (s.enabled ? badge("active", "success") : badge("paused", "warning"));

/**
 * Recurring job schedules (GET /admin/job-schedules): what each runs, how
 * often, and when next, and one in a sheet over them at its own address.
 */
export function schedulesPanel(panel: HTMLElement, root: HTMLElement, instance: CoreInstance, open: string | null, signal: AbortSignal): void {
  const { api, basePath } = instance;
  const slot = panel.querySelector<HTMLElement>("[data-slot=list]")!;
  const memory = listMemory("[data-screen=jobs]", `schedules ${basePath}`, () => ({}), { atList: open === null, signal });
  const list = resource(() => api.listJobSchedules(), draw, signal);

  function draw(): void {
    const state = list.get();
    if (state.status === "loading") return redraw(slot, skeleton("Loading schedules…"));
    queueMicrotask(memory.drawn);
    if (state.status === "error") return redraw(slot, failed("schedules", state, list.reload));
    if (state.data.length === 0) return redraw(slot, emptyState("No schedules", h("p", null, "Schedules come from happyview.toml, warm XRPC caches, and the admin API.")));
    redraw(slot, [
      staleNotice(state, list.reload),
      h(
        "div",
        { class: "hv-table-wrap" },
        stackedTable(
          h(
            "table",
            { class: "hv-table hv-table--keep-case" },
            h("caption", { class: "hv-visually-hidden" }, "Job schedules"),
            h("thead", null, h("tr", null, ["schedule", "job type", "runs", "next run", "source"].map((column) => h("th", { scope: "col" }, column)))),
            h(
              "tbody",
              null,
              state.data.map((s) =>
                h(
                  "tr",
                  { "data-muted": s.enabled ? undefined : "true" },
                  h("th", { scope: "row" }, h("a", { class: "hv-mono", href: `${basePath}${corePaths.schedule(s.id)}` }, s.id)),
                  h("td", { class: "hv-mono" }, s.jobType),
                  h("td", { class: "hv-mono" }, cadence(s)),
                  h("td", null, s.enabled ? stacked(s.nextRunAt) : badge("paused", "warning")),
                  h("td", null, badge(SCHEDULE_SOURCES[s.source])),
                ),
              ),
            ),
          ),
        ),
      ),
    ]);
  }

  if (open) scheduleSheet(root, instance, open, list.reload, signal);
}

/**
 * One schedule (GET /admin/job-schedules/{id}): its cadence, what it does
 * about missed runs, its retries, and its input. Pause and resume any of
 * them; delete only one saved through the API, since happyview.toml or a
 * warm cache owns the rest. Closing it goes back to the schedules.
 */
function scheduleSheet(root: HTMLElement, instance: CoreInstance, id: string, changed: () => void, signal: AbortSignal): void {
  const { api, basePath } = instance;
  const sheet = root.querySelector<HTMLDialogElement>("#schedule-sheet")!;
  const $ = <E extends Element>(selector: string) => sheet.querySelector<E>(selector)!;
  const header = $<HTMLElement>(".hv-page-header");
  const body = $<HTMLElement>("[data-slot=body]");
  const deleting = root.querySelector<HTMLDialogElement>("#schedule-delete")!;
  const name = memberNames(api, signal);
  const detail = resource(() => api.getJobSchedule(id), draw, signal);
  let busy: "pause" | "resume" | null = null;
  let input = "";

  const act = async (action: "pause" | "resume") => {
    busy = action;
    draw();
    try {
      await (action === "pause" ? api.pauseJobSchedule(id) : api.resumeJobSchedule(id));
      detail.reload();
      changed();
    } catch (cause) {
      toast(cause instanceof Error ? cause.message : "That didn't work.", "error");
    } finally {
      busy = null;
      draw();
    }
  };

  const actions = (s: JobSchedule): HTMLElement[] => {
    const press = (action: "pause" | "resume", label: string) => {
      const pressed = button({ variant: action === "resume" ? "primary" : "secondary", "data-keep": "schedule-run", "data-needs": "jobs:manage", onclick: () => busy || void act(action) }, label);
      if (busy === action) loading(pressed, true);
      return pressed;
    };
    return [
      s.lastJobId ? h("a", { class: "hv-button hv-button--secondary", href: `${basePath}${corePaths.job(s.lastJobId)}` }, h("span", { class: "hv-button-body" }, "Last job")) : null,
      s.enabled ? press("pause", "Pause") : press("resume", "Resume"),
      s.source === "admin"
        ? button(
            {
              variant: "danger",
              "data-needs": "jobs:manage",
              onclick: (event) => {
                deleting.querySelector("[data-slot=body]")!.textContent = `No more ${s.jobType} jobs will be queued on it. Jobs it already queued keep running.`;
                openDialog(deleting, event.currentTarget as HTMLElement);
              },
            },
            "Delete",
          )
        : null,
    ].filter((part) => part !== null);
  };

  function draw(): void {
    const loaded = detail.get();
    const waiting = viewState(loaded, "this schedule", detail.reload);
    header.hidden = body.hidden = waiting !== null;
    redraw($("[data-slot=state]"), waiting ?? staleNotice(loaded, detail.reload));
    redraw(
      $("[data-slot=all]"),
      loaded.status === "error" && loaded.kind === "not-found" && button({ onclick: () => host().navigate(`${basePath}${corePaths.schedules()}`) }, "All schedules"),
    );
    if (loaded.status !== "ready") return;
    const s = loaded.data;
    const title = $<HTMLElement>("[data-slot=title]");
    title.textContent = s.id;
    title.classList.add("hv-mono");
    $("[data-slot=type]").textContent = s.jobType;
    const bar = $<HTMLElement>("[data-slot=actions]");
    const shown = actions(s);
    const held = bar.contains(document.activeElement);
    headerPart(bar, "actions").hidden = shown.length === 0;
    redraw(bar, shown);
    if (held && !bar.contains(document.activeElement)) (bar.querySelector("button") ?? sheet.querySelector<HTMLElement>("[data-hv-close]"))?.focus();
    redraw(
      $("[data-slot=facts]"),
      h(
        "dl",
        { class: "hv-facts" },
        fact("status", enabledBadge(s)),
        fact("runs", h("span", { class: "hv-mono" }, s.cron ? `${s.cron} (UTC)` : cadence(s))),
        fact("missed runs", s.missed === "skip" ? "skipped" : "run once"),
        fact("next run", s.enabled ? stacked(s.nextRunAt) : muted("paused")),
        fact("last run", s.lastRunAt ? stacked(s.lastRunAt) : muted("not yet")),
        fact("retries", s.maxRetries > 0 ? `up to ${s.maxRetries}, the first after ${formatDuration(s.backoffMs ?? 30_000)}, then doubling` : muted("none")),
        fact("source", badge(SCHEDULE_SOURCES[s.source])),
        s.source === "admin" && s.createdBy && fact("created by", s.createdBy.startsWith("did:") ? name(s.createdBy) : s.createdBy),
        fact("created at", stacked(s.createdAt)),
      ),
    );
    const next = JSON.stringify(s.input ?? null, null, 2);
    if (next !== input) {
      input = next;
      redraw($("[data-slot=code]"), codeView(next, "Input"));
    }
  }

  confirming(
    deleting,
    async () => {
      await api.deleteJobSchedule(id);
      toast(`Deleted ${id}.`);
      changed();
      host().navigate(`${basePath}${corePaths.schedules()}`);
    },
    {},
    signal,
  );
  sheet.addEventListener("hv-dialog-close", () => host().returnTo(`${basePath}${corePaths.schedules()}`), { once: true, signal });
  openDialog(sheet);
  requestAnimationFrame(() => sheet.open && !sheet.contains(document.activeElement) && sheet.querySelector<HTMLElement>("[data-hv-close]")?.focus());
  draw();
}
