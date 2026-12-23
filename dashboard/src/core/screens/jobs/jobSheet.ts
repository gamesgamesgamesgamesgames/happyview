import { openDialog } from "@happyview/design-system/behaviors";
import type { BackfillFailures } from "../../data/api";
import type { Job } from "../../data/types";
import { badge, stacked } from "../../dom/bits";
import { codeView } from "../../dom/code";
import { confirming } from "../../dom/confirm";
import { copyButton } from "../../dom/copy";
import { button, fact, h, loading, redraw } from "../../dom/h";
import { host } from "../../dom/host";
import { headerPart } from "../../dom/pageHeader";
import { resource, staleNotice, viewState, type Resource } from "../../dom/resource";
import { formatCount } from "../../format";
import { corePaths } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { memberNames } from "../../ui/memberName";
import { toast } from "../../ui/toasts";
import { kindLabel, retryPlan } from "./failures";
import { duration, isActive, isBackfill, jobNote, jobOutcome, progressLine, runByExecutor } from "./jobFormat";
import { jobLogs } from "./logs";
import { backfillProgressView, jobStats } from "./progress";
import { summaryOf, type ProgressPoint } from "./stats";

/** How often a moving job is read again while its sheet is visible. */
const POLL_MS = 3000;
const MOVING = ["pending", "running", "pausing", "cancelling"];
const muted = (text: string) => h("span", { class: "hv-muted" }, text);

/**
 * One job (GET /admin/jobs/:id) in a sheet over the list: its status and
 * timing, its error if it failed, what its script logged, and its input,
 * progress, and result as JSON. Pause, resume, and cancel where its state
 * allows them. Closing it goes back to the list.
 */
export function jobSheet(root: HTMLElement, instance: CoreInstance, id: string, signal: AbortSignal): void {
  const { api, basePath } = instance;
  const sheet = root.querySelector<HTMLDialogElement>("#job-sheet")!;
  const $ = <E extends Element>(selector: string) => sheet.querySelector<E>(selector)!;
  const header = $<HTMLElement>(".hv-page-header");
  const body = $<HTMLElement>("[data-slot=body]");
  const cancelling = root.querySelector<HTMLDialogElement>("#job-cancel")!;
  const name = memberNames(api, signal);
  const names = new Map<string, HTMLElement>();
  const history: ProgressPoint[] = [];
  const detail = resource(() => api.getJob(id), draw, signal);
  let busy: "pause" | "resume" | null = null;
  let logsActive: ((active: boolean) => void) | undefined;
  let failures: Resource<BackfillFailures> | undefined;
  let code = "";
  let timer: ReturnType<typeof setInterval> | undefined;
  let moving = false;

  const stop = () => {
    if (timer !== undefined) clearInterval(timer);
    timer = undefined;
  };
  const watch = () => {
    if (!moving) return stop();
    if (timer === undefined && document.visibilityState !== "hidden") timer = setInterval(detail.reload, POLL_MS);
  };
  document.addEventListener(
    "visibilitychange",
    () => {
      if (document.visibilityState === "hidden") return stop();
      if (moving) detail.reload();
      watch();
    },
    { signal },
  );
  signal.addEventListener("abort", stop);

  const act = async (action: "pause" | "resume") => {
    busy = action;
    draw();
    try {
      await (action === "pause" ? api.pauseJob(id) : api.resumeJob(id));
      detail.reload();
    } catch (cause) {
      toast(cause instanceof Error ? cause.message : "That didn't work.", "error");
    } finally {
      busy = null;
      draw();
    }
  };

  const actions = (job: Job): HTMLButtonElement[] => {
    if (!isActive(job)) return [];
    const shown: HTMLButtonElement[] = [];
    const press = (action: "pause" | "resume", variant: "primary" | "secondary", label: string) => {
      const pressed = button({ variant, "data-keep": "job-run", "data-needs": "jobs:manage", onclick: () => busy || void act(action) }, label);
      if (busy === action) loading(pressed, true);
      shown.push(pressed);
    };
    if (job.status === "running") press("pause", "secondary", "Pause");
    if (job.status === "paused") press("resume", "primary", "Resume");
    if (job.status !== "cancelling") {
      shown.push(
        button(
          {
            variant: "danger",
            "data-keep": "job-cancel",
            "data-needs": "jobs:manage",
            onclick: (event) => {
              cancelling.querySelector(".hv-dialog-title")!.textContent = `Cancel this ${job.type} job?`;
              cancelling.querySelector("[data-slot=body]")!.textContent =
                job.status === "running" ? "It stops at its next checkpoint. What it has done so far stays done." : "It won't run.";
              openDialog(cancelling, event.currentTarget as HTMLElement);
            },
          },
          "Cancel job",
        ),
      );
    }
    return shown;
  };

  const createdBy = (who: string) => {
    if (!who.startsWith("did:")) return who;
    return names.get(who) ?? names.set(who, name(who)).get(who)!;
  };

  const facts = (job: Job, summarised: boolean) => {
    const ran = duration(job);
    const outcome = jobOutcome(job);
    return h(
      "dl",
      { class: "hv-facts" },
      fact("status", badge(outcome.label, outcome.tone)),
      !summarised && fact("progress", progressLine(job.progress) ?? muted("none reported")),
      fact(job.completedAt ? "ran for" : "running for", [ran ?? muted("not started"), job.attempt > 1 && h("span", { class: "hv-sub" }, `attempt ${job.attempt}`)]),
      fact("created at", stacked(job.createdAt)),
      fact("started at", job.startedAt ? stacked(job.startedAt) : muted("not yet")),
      fact("completed at", job.completedAt ? stacked(job.completedAt) : muted("not yet")),
      job.createdBy && fact("created by", createdBy(job.createdBy), true),
      job.error && fact("error", h("span", { class: "hv-danger-text" }, job.error), true),
    );
  };

  /** Input, progress, and result as JSON, drawn again only when they change; an open Raw progress stays open. */
  const drawCode = (job: Job, summarised: boolean) => {
    const progress = JSON.stringify(job.progress ?? null, null, 2);
    const result = job.result !== null && job.result !== undefined ? JSON.stringify(job.result, null, 2) : null;
    const input = JSON.stringify(job.input ?? null, null, 2);
    const next = JSON.stringify([input, progress, result, summarised]);
    if (next === code) return;
    code = next;
    const slot = $<HTMLElement>("[data-slot=code]");
    const open = slot.querySelector("details")?.open ?? false;
    redraw(slot, [
      codeView(input, "Input"),
      summarised ? h("details", { class: "hv-raw", open }, h("summary", null, "Raw progress"), codeView(progress, "Progress")) : codeView(progress, "Progress"),
      result !== null && codeView(result, "Result"),
    ]);
  };

  function draw(): void {
    const loaded = detail.get();
    const waiting = viewState(loaded, "this job", detail.reload);
    header.hidden = body.hidden = waiting !== null;
    redraw($("[data-slot=state]"), waiting ?? staleNotice(loaded, detail.reload));
    redraw(
      $("[data-slot=all-jobs]"),
      loaded.status === "error" && loaded.kind === "not-found" && button({ onclick: () => host().navigate(`${basePath}${corePaths.jobs()}`) }, "All jobs"),
    );
    moving = loaded.status === "ready" && MOVING.includes(loaded.data.status);
    watch();
    if (loaded.status !== "ready") return;
    const job = loaded.data;
    const summary = summaryOf(job);
    if (typeof summary?.processed === "number" && history[history.length - 1]?.processed !== summary.processed) {
      history.push({ at: Date.now(), processed: summary.processed });
      if (history.length > 60) history.shift();
    }
    const outcome = jobOutcome(job);
    $("[data-slot=title]").textContent = job.type;
    $("[data-slot=id]").textContent = job.id;
    if (!$("[data-slot=copy]").hasChildNodes()) redraw($("[data-slot=copy]"), copyButton(root.querySelector<HTMLTemplateElement>("template[data-copy]")!, job.id, "Copy job ID"));
    const shown = actions(job);
    const bar = $<HTMLElement>("[data-slot=actions]");
    const held = bar.contains(document.activeElement);
    headerPart(bar, "actions").hidden = shown.length === 0;
    redraw(bar, shown);
    // The button pressed went with the state it changed: focus stays in the sheet.
    if (held && !bar.contains(document.activeElement)) (bar.querySelector("button") ?? sheet.querySelector<HTMLElement>("[data-hv-close]"))?.focus();
    // Left to the collections' own backfills (the network store's): nothing failed, and it says why.
    redraw(
      $("[data-slot=progress]"),
      outcome.handedOff
        ? h("p", { class: "hv-notice", role: "note" }, `Handled by the network store's backfill. ${jobNote(job) ?? ""}`)
        : summary
          ? jobStats(job, summary, history)
          : isBackfill(job) && backfillProgressView(job),
    );
    const leftOut =
      isBackfill(job) &&
      !outcome.handedOff &&
      !runByExecutor(job) &&
      job.status === "completed" &&
      summary !== null &&
      summary.total !== null &&
      summary.processed !== null &&
      summary.processed < summary.total;
    if (leftOut && !failures) failures = resource(() => api.backfillFailures(job.id), drawFailures, signal);
    if (leftOut) drawFailures();
    else redraw($("[data-slot=failures]"), null);
    redraw($("[data-slot=facts]"), facts(job, summary !== null));
    const logs = $<HTMLElement>("[data-slot=logs-section]");
    logs.hidden = isBackfill(job);
    if (!isBackfill(job)) {
      logsActive ??= jobLogs($("[data-slot=logs]"), api, job.id, signal);
      logsActive(moving);
    }
    drawCode(job, summary !== null);
  }

  /** Why a finished backfill left some repos out, by kind, and Retry failed for the kinds HappyView retries. */
  function drawFailures(): void {
    const slot = $<HTMLElement>("[data-slot=failures]");
    const loaded = failures!.get();
    // An older release without the route, or nothing recorded: nothing to say.
    if (loaded.status === "loading" || (loaded.status === "error" && loaded.kind === "not-found")) return redraw(slot, null);
    const heading = h("h2", { id: "failures-heading", class: "hv-section-title" }, "couldn't be fetched");
    if (loaded.status === "error") {
      return redraw(
        slot,
        h(
          "section",
          { class: "hv-section", "aria-labelledby": "failures-heading" },
          heading,
          h("div", { class: "hv-inline", role: "alert" }, h("p", { class: "hv-muted" }, "Couldn't load what failed."), button({ onclick: failures!.reload }, "Try again")),
        ),
      );
    }
    if (loaded.data.counts.length === 0) return redraw(slot, null);
    const plan = retryPlan(loaded.data);
    const retry = root.querySelector<HTMLDialogElement>("#job-retry")!;
    redraw(
      slot,
      h(
        "section",
        { class: "hv-section", "aria-labelledby": "failures-heading" },
        h(
          "div",
          { class: "hpu-section-head" },
          heading,
          plan.count > 0 &&
            button(
              {
                "data-keep": "job-retry",
                "data-needs": "backfill:create",
                onclick: (event) => {
                  retry.querySelector(".hv-dialog-title")!.textContent = `Retry ${formatCount(plan.count)} ${plan.noun}?`;
                  redraw(retry.querySelector("[data-slot=body]")!, [
                    h("p", null, `A new backfill tries these again: ${plan.words}.`),
                    plan.left && h("p", { class: "hv-sub" }, `Not retried: ${plan.left}.`),
                  ]);
                  retryKinds = plan.kinds;
                  openDialog(retry, event.currentTarget as HTMLElement);
                },
              },
              "Retry failed",
            ),
        ),
        h(
          "ul",
          { class: "hv-list" },
          loaded.data.counts.map((c) =>
            h("li", null, h("span", { class: "hv-num" }, formatCount(c.count)), ` ${kindLabel(c.kind)}`, !c.retryable && h("span", { class: "hv-sub" }, " (not retried)")),
          ),
        ),
      ),
    );
  }
  let retryKinds: string[] = [];

  confirming(
    cancelling,
    async () => {
      await api.cancelJob(id);
      detail.reload();
    },
    {},
    signal,
  );
  confirming(
    root.querySelector<HTMLDialogElement>("#job-retry")!,
    async () => {
      const { id: next } = await api.retryBackfillFailures(id, retryKinds);
      host().navigate(`${basePath}${corePaths.job(next)}`);
    },
    {},
    signal,
  );
  sheet.addEventListener("hv-dialog-close", () => host().returnTo(`${basePath}${corePaths.jobs()}`), { once: true, signal });
  openDialog(sheet);
  // Opened as the page loads, the browser may not have focused into it yet.
  requestAnimationFrame(() => sheet.open && !sheet.contains(document.activeElement) && sheet.querySelector<HTMLElement>("[data-hv-close]")?.focus());
  draw();
}
