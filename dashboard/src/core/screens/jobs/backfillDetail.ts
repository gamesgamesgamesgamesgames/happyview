import { openDialog } from "@happyview/design-system/behaviors";
import type { BackfillCollection, BackfillFailures } from "../../data/api";
import type { BackfillInfo, Job } from "../../data/types";
import { badge } from "../../dom/bits";
import { confirming } from "../../dom/confirm";
import { button, fact, h, loading, redraw, type Child } from "../../dom/h";
import { host } from "../../dom/host";
import { resource, type Resource } from "../../dom/resource";
import { formatBytes, formatCount, formatTimestamp } from "../../format";
import { corePaths } from "../../routes";
import type { CoreInstance } from "../../shell/instance";
import { memberNames } from "../../ui/memberName";
import { toast } from "../../ui/toasts";
import { ownerName } from "./backfill";
import {
  accountsOf,
  clearable,
  continuable,
  errorNote,
  hookLine,
  isReplay,
  PHASES,
  phaseStates,
  replayFraction,
  sourceLabel,
  summaryParts,
  type Phase,
  type PhaseState,
} from "./backfillRules";
import { kindLabel, retryPlan } from "./failures";
import { jobOutcome, runByExecutor } from "./jobFormat";
import { lazyList } from "./lazyList";

const MOVING = ["running", "pausing", "cancelling"];
/** How often what moves under a running backfill is read again: its failures, and its executor's own account of the collection. */
const SLOW_POLL_MS = 15_000;
const muted = (text: string) => h("span", { class: "hv-muted" }, text);

const PHASE_LABELS: Record<Phase, string> = {
  discovering_repos: "Discovering accounts",
  resolving_pds: "Resolving data servers",
  fetching_records: "Fetching records",
};

const STATE_BADGES: Record<PhaseState, [string, Parameters<typeof badge>[1]]> = {
  done: ["done", "success"],
  running: ["running", "accent"],
  paused: ["paused", "warning"],
  stopped: ["stopped", "danger"],
  waiting: ["not yet", "neutral"],
};

const REPLAY_LABELS: Record<string, string> = { replaying_accounts: "Replaying account events", retrying_blocks: "Retrying archive blocks" };

const hostOf = (endpoint: string) => {
  try {
    return new URL(endpoint).hostname;
  } catch {
    return endpoint;
  }
};

export type BackfillView = {
  facts(job: Job, b: BackfillInfo): Child[];
  actions(job: Job, b: BackfillInfo): HTMLElement[];
  draw(job: Job, b: BackfillInfo): void;
};

/**
 * What a backfill's sheet shows beyond a job's: its collection, accounts and
 * source; why HappyView paused it; its phases, each with the accounts or data
 * servers behind it; a replay's place in the archive; its record scripts;
 * what an executor says about its collection; and its failures by kind, each
 * with the accounts and their errors. Continue discovery for a crawl whose
 * relay listing stopped short, and Clear details once it's finished.
 */
export function backfillView(root: HTMLElement, sheet: HTMLElement, instance: CoreInstance, id: string, redrawSheet: () => void, signal: AbortSignal): BackfillView {
  const { api, basePath } = instance;
  const $ = <E extends Element>(selector: string) => sheet.querySelector<E>(selector)!;
  const name = memberNames(api, signal);
  const retry = root.querySelector<HTMLDialogElement>("#job-retry")!;
  const clearing = root.querySelector<HTMLDialogElement>("#job-clear")!;
  let others: Resource<Job[]> | undefined;
  let failures: Resource<BackfillFailures> | undefined;
  let store: Resource<BackfillCollection> | undefined;
  let slowTimer: ReturnType<typeof setInterval> | undefined;
  let retryKinds: string[] = [];
  let starting = false;
  let shown: { job: Job; b: BackfillInfo } | undefined;

  const accounts = lazyList({
    summary: "accounts",
    load: (cursor) => api.backfillRepos(id, { phase: "discovered", cursor }).then((page) => ({ items: page.repos, cursor: page.cursor })),
    row: (repo) => name(repo.did),
    empty: "None waiting.",
    note: () => shown?.b.recentCompletionsLimit !== null && h("p", { class: "hv-sub" }, "Waiting to be fetched."),
    signal,
  });
  const servers = lazyList({
    summary: "data servers",
    load: () => api.backfillPdsSummary(id).then((items) => ({ items, cursor: null })),
    row: (pds) => [
      h("span", { class: "hv-mono hv-break" }, hostOf(pds.pdsEndpoint)),
      h(
        "span",
        { class: "hv-sub" },
        ` ${formatCount(pds.completedRepos)} of ${formatCount(pds.totalRepos)} accounts · ${formatCount(pds.totalRecords)} records${pds.rateLimited > 0 ? ` · ${formatCount(pds.rateLimited)} rate limited` : ""}`,
      ),
    ],
    empty: "No data servers yet.",
    signal,
  });
  const fetched = lazyList({
    summary: "accounts",
    load: (cursor) => api.backfillRepos(id, { phase: "fetched", cursor }).then((page) => ({ items: page.repos, cursor: page.cursor })),
    row: (repo) => [name(repo.did), h("span", { class: "hv-sub" }, ` ${formatCount(repo.recordsFetched)} ${repo.recordsFetched === 1 ? "record" : "records"}`)],
    empty: "None fetched yet.",
    note: () => {
      const limit = shown?.b.recentCompletionsLimit;
      return typeof limit === "number" && h("p", { class: "hv-sub" }, `The last ${formatCount(limit)} fetched.`);
    },
    signal,
  });
  const lists: Partial<Record<Phase, ReturnType<typeof lazyList>>> = { discovering_repos: accounts, resolving_pds: servers, fetching_records: fetched };
  const kinds = new Map<string, ReturnType<typeof lazyList>>();
  const kindList = (kind: string) => {
    let list = kinds.get(kind);
    if (!list) {
      list = lazyList({
        summary: kind,
        load: (cursor) => api.backfillErrors(id, { kind, cursor }).then((page) => ({ items: page.errors, cursor: page.cursor })),
        row: (e) => [name(e.did), h("div", { class: "hv-sub" }, e.message)],
        empty: "No accounts recorded.",
        signal,
      });
      kinds.set(kind, list);
    }
    return list;
  };

  const phaseRows = PHASES.map((phase) => {
    const state = h("span");
    const count = h("span", { class: "hv-sub" });
    const item = h("li", { class: "hv-phase" }, h("div", { class: "hv-phase-head" }, h("span", { class: "hv-phase-name" }, PHASE_LABELS[phase]), state, count), lists[phase]!.element);
    return { phase, item, state, count };
  });
  const stages = h(
    "section",
    { class: "hv-section", "aria-labelledby": "job-stages-heading" },
    h("h2", { id: "job-stages-heading", class: "hv-section-title" }, "stages"),
    h("ol", { class: "hv-plain-list hv-phases" }, phaseRows.map((r) => r.item)),
  );

  const stopSlow = () => {
    if (slowTimer !== undefined) clearInterval(slowTimer);
    slowTimer = undefined;
  };
  signal.addEventListener("abort", stopSlow);

  const phaseCount = (phase: Phase, b: BackfillInfo, discovering: boolean): string => {
    if (phase === "discovering_repos") return b.totalRepos === null ? "" : `${formatCount(b.totalRepos)} found${discovering ? " so far" : ""}`;
    const total = formatCount(b.totalRepos ?? 0);
    if (phase === "resolving_pds") return `${formatCount(b.resolvedRepos ?? b.processedRepos ?? 0)} of ${total} resolved`;
    return `${formatCount(b.processedRepos ?? 0)} of ${total} accounts · ${formatCount(b.totalRecords ?? 0)} records`;
  };

  const drawStages = (job: Job, b: BackfillInfo) => {
    const parts: Child[] = [];
    if (isReplay(b)) {
      if (b.replay) parts.push(replayView(job, b));
    } else if (!runByExecutor(job) && !jobOutcome(job).handedOff) {
      const states = phaseStates(job, b);
      for (const row of phaseRows) {
        const [label, tone] = STATE_BADGES[states[row.phase]];
        row.state.replaceChildren(badge(label, tone));
        row.count.textContent = states[row.phase] === "waiting" ? "" : phaseCount(row.phase, b, !b.discoveryComplete);
        lists[row.phase]!.element.hidden = states[row.phase] === "waiting";
      }
      parts.push(stages);
    }
    if (b.hooks) parts.push(hooksView(job, b));
    redraw($("[data-slot=stages]"), parts);
  };

  const replayView = (job: Job, b: BackfillInfo) => {
    const r = b.replay!;
    const fraction = replayFraction(r);
    const label = REPLAY_LABELS[b.stage] ?? "Replaying records";
    return h(
      "section",
      { class: "hv-section", "aria-labelledby": "job-replay-heading" },
      h("h2", { id: "job-replay-heading", class: "hv-section-title" }, "replay"),
      h(
        "div",
        { class: "hv-progress" },
        h(
          "div",
          {
            class: "hv-progress-bar",
            role: "progressbar",
            "aria-label": label,
            "aria-valuemin": 0,
            "aria-valuemax": 100,
            ...(fraction === null ? {} : { "aria-valuenow": Math.round(fraction * 100) }),
          },
          h("span", { style: { width: `${(fraction ?? 0) * 100}%` } }),
        ),
        h(
          "p",
          { class: "hv-progress-line" },
          h("span", null, label),
          h("span", { class: "hv-sub" }, r.throughSeq !== null && r.tipSeq !== null ? `seq ${formatCount(r.throughSeq)} of ${formatCount(r.tipSeq)}` : "waiting for the archive plan"),
        ),
        h(
          "p",
          { class: "hv-progress-line" },
          h("span", { class: "hv-sub" }, `${formatBytes(r.bytes)} downloaded`),
          r.blocksFailed > 0 && h("span", { class: "hv-danger-text" }, `${formatCount(r.blocksFailed)} failed ${r.blocksFailed === 1 ? "block" : "blocks"}`),
        ),
      ),
      job.status === "failed" && h("p", { class: "hv-sub" }, "Resume carries on from its saved sweeps."),
    );
  };

  const hooksView = (job: Job, b: BackfillInfo) => {
    const line = hookLine(b.hooks!, !MOVING.includes(job.status));
    return h(
      "section",
      { class: "hv-section", "aria-labelledby": "job-hooks-heading" },
      h("h2", { id: "job-hooks-heading", class: "hv-section-title" }, "record scripts"),
      h(
        "p",
        { class: "hv-progress-line" },
        line.parts.join(" · "),
        line.deadLettered > 0 && [
          " · ",
          `${formatCount(line.deadLettered)} in `,
          h("a", { href: `${basePath}${corePaths.scriptsTab("dead-letters")}` }, "Dead Letters"),
        ],
      ),
      line.scriptShare && h("p", { class: "hv-sub" }, line.scriptShare),
    );
  };

  const drawStore = (job: Job, b: BackfillInfo) => {
    const slot = $("[data-slot=store]");
    if (!runByExecutor(job) || !b.collection) return redraw(slot, null);
    store ??= resource(() => api.backfillCollection(b.collection!), redrawSheet, signal);
    const loaded = store.get();
    if (loaded.status !== "ready" || !loaded.data.summary) return redraw(slot, null);
    const { executor, summary } = loaded.data;
    const parts = summaryParts(summary, formatTimestamp);
    redraw(
      slot,
      h(
        "section",
        { class: "hv-section", "aria-labelledby": "job-store-heading" },
        h("h2", { id: "job-store-heading", class: "hv-section-title" }, `in ${ownerName(executor ?? "network-store").replace(/^The /, "the ")}`),
        h("p", null, summary.message),
        parts.length > 0 && h("p", { class: "hv-sub" }, parts.join(", ")),
      ),
    );
  };

  const openRetry = (event: Event, data: BackfillFailures, only?: string) => {
    const plan = retryPlan(only ? { counts: data.counts.filter((c) => c.kind === only) } : data);
    retry.querySelector(".hv-dialog-title")!.textContent = `Retry ${formatCount(plan.count)} ${plan.noun}?`;
    redraw(retry.querySelector("[data-slot=body]")!, [
      h("p", null, `A new backfill tries these again: ${plan.words}.`),
      !only && plan.left && h("p", { class: "hv-sub" }, `Not retried: ${plan.left}.`),
    ]);
    retryKinds = plan.kinds;
    openDialog(retry, event.currentTarget as HTMLElement);
  };

  const drawFailures = (job: Job) => {
    const slot = $("[data-slot=failures]");
    if (!failures) return redraw(slot, null);
    const loaded = failures.get();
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
          h("div", { class: "hv-inline", role: "alert" }, h("p", { class: "hv-muted" }, "Couldn't load what failed."), button({ onclick: failures.reload }, "Try again")),
        ),
      );
    }
    const data = loaded.data;
    if (data.counts.length === 0) return redraw(slot, null);
    const plan = retryPlan(data);
    // A running backfill may still retry them itself.
    const retryable = !MOVING.includes(job.status);
    const total = data.counts.reduce((n, c) => n + c.count, 0);
    redraw(
      slot,
      h(
        "section",
        { class: "hv-section", "aria-labelledby": "failures-heading" },
        h(
          "div",
          { class: "hv-section-head" },
          heading,
          retryable && plan.count > 0 && button({ "data-keep": "job-retry", "data-needs": "backfill:create", onclick: (event) => openRetry(event, data) }, "Retry failed"),
        ),
        data.capped && data.cap !== undefined && h("p", { class: "hv-sub" }, `The accounts below are the first ${formatCount(data.cap)} of ${formatCount(total)}.`),
        h(
          "ul",
          { class: "hv-plain-list hv-failure-kinds" },
          data.counts.map((c) => {
            const list = kindList(c.kind);
            list.summarise([h("span", { class: "hv-num" }, formatCount(c.count)), ` ${kindLabel(c.kind)}`, !c.retryable && h("span", { class: "hv-sub" }, " (not retried)")]);
            return h(
              "li",
              null,
              list.element,
              retryable &&
                c.retryable &&
                data.counts.length > 1 &&
                button({ size: "sm", variant: "ghost", "data-keep": `job-retry-${c.kind}`, "data-needs": "backfill:create", onclick: (event) => openRetry(event, data, c.kind) }, "Retry these"),
            );
          }),
        ),
      ),
    );
  };

  const continueDiscovery = async (pressed: HTMLButtonElement, open: { collection: string; relayCursor: string }[]) => {
    if (starting) return;
    starting = true;
    loading(pressed, true);
    const started: string[] = [];
    try {
      for (const d of open) started.push((await api.startBackfill({ collection: d.collection, source: "crawl", relayCursor: d.relayCursor })).jobId);
    } catch (cause) {
      toast(cause instanceof Error ? cause.message : "Couldn't continue discovery.", "error");
    } finally {
      starting = false;
      loading(pressed, false);
      others?.reload();
    }
    if (started.length === 0) return;
    toast(started.length === 1 ? "Discovery goes on in a new backfill." : `Discovery goes on in ${started.length} new backfills.`);
    host().navigate(`${basePath}${corePaths.job(started[0]!)}`);
  };

  const stillOpen = (job: Job, b: BackfillInfo) => {
    if (job.status !== "completed" || b.source !== "crawl" || !b.discoveryUnfinished.some((d) => d.relayCursor)) return [];
    others ??= resource(() => api.listBackfills(), redrawSheet, signal);
    const loaded = others.get();
    return loaded.status === "ready" ? continuable(job, b, loaded.data) : [];
  };

  confirming(
    retry,
    async () => {
      const { id: next } = await api.retryBackfillFailures(id, retryKinds);
      host().navigate(`${basePath}${corePaths.job(next)}`);
    },
    {},
    signal,
  );
  confirming(
    clearing,
    async () => {
      await api.clearBackfillDetails(id);
      toast("Cleared this backfill's details.");
      for (const list of [accounts, servers, fetched]) list.reset();
    },
    {},
    signal,
  );

  return {
    facts(job, b) {
      const who = accountsOf(b);
      const outcome = jobOutcome(job);
      return [
        fact("collection", b.collection ? h("span", { class: "hv-mono hv-break" }, b.collection) : muted("every collection")),
        fact("accounts", typeof who === "string" ? who : name(who.did)),
        fact("source", badge(sourceLabel(b.source))),
        b.rateLimited > 0 && fact("rate limited", `${formatCount(b.rateLimited)} answers, each waited out`),
        b.note && !outcome.handedOff && fact(MOVING.includes(job.status) ? "status" : "result", b.note, true),
        // HappyView's own pause says why in a notice.
        job.error && job.status !== "paused" && (outcome.label === "failed" || job.status === "failed")
          ? fact("error", h("span", { class: "hv-danger-text" }, job.error), true)
          : job.error && job.status !== "paused" && fact("note", errorNote(job.error), true),
      ];
    },

    actions(job, b) {
      const shownActions: HTMLElement[] = [];
      const open = stillOpen(job, b);
      if (open.length > 0) {
        const pressed = button({ variant: "primary", "data-keep": "job-continue", "data-needs": "backfill:create", onclick: () => void continueDiscovery(pressed, open) }, "Continue discovery");
        shownActions.push(pressed);
      }
      if (!runByExecutor(job) && clearable(job, b)) {
        shownActions.push(
          button({ "data-keep": "job-clear", "data-needs": "backfill:create", onclick: (event) => openDialog(clearing, event.currentTarget as HTMLElement) }, "Clear details"),
        );
      }
      return shownActions;
    },

    draw(job, b) {
      shown = { job, b };
      const open = stillOpen(job, b);
      redraw($("[data-slot=notices]"), [
        job.status === "paused" && job.error && h("p", { class: "hv-notice", role: "note" }, job.error),
        open.length > 0 &&
          h(
            "p",
            { class: "hv-notice", role: "note" },
            `The relay's listing stopped short for ${open.map((d) => d.collection).join(", ")}. Continue discovery starts a new backfill from where it stopped.`,
          ),
      ]);
      drawStages(job, b);
      if (!runByExecutor(job) && !jobOutcome(job).handedOff) failures ??= resource(() => api.backfillFailures(id), redrawSheet, signal);
      drawFailures(job);
      drawStore(job, b);
      const moving = MOVING.includes(job.status) && document.visibilityState !== "hidden";
      if (moving && slowTimer === undefined) {
        slowTimer = setInterval(() => {
          failures?.reload();
          store?.reload();
        }, SLOW_POLL_MS);
      } else if (!moving) stopSlow();
    },
  };
}
